<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type {
		HomeboxSettings,
		HomeboxSettingsInput,
		PaperlessSettings,
		PaperlessSettingsInput
	} from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';

	type Message = { kind: 'ok' | 'error'; text: string } | null;

	let loadError = $state('');
	let switchedOn = $state(true);

	let paperless = $state<PaperlessSettings | null>(null);
	let pUrl = $state('');
	let pToken = $state('');
	let pRemove = $state(false);
	let pBusy = $state(false);
	let pMessage = $state<Message>(null);

	let homebox = $state<HomeboxSettings | null>(null);
	let hUrl = $state('');
	let hUser = $state('');
	let hPassword = $state('');
	let hRemovePassword = $state(false);
	let hToken = $state('');
	let hRemoveToken = $state(false);
	let hBusy = $state(false);
	let hMessage = $state<Message>(null);

	function fillPaperless(s: PaperlessSettings) {
		paperless = s;
		pUrl = s.url ?? '';
		pToken = '';
		pRemove = false;
	}

	function fillHomebox(s: HomeboxSettings) {
		homebox = s;
		hUrl = s.url ?? '';
		hUser = s.username ?? '';
		hPassword = '';
		hToken = '';
		hRemovePassword = false;
		hRemoveToken = false;
	}

	async function load() {
		loadError = '';
		try {
			const [p, h, outbound] = await Promise.all([
				api().paperlessSettings(),
				api().homeboxSettings(),
				api().outboundSettings()
			]);
			switchedOn = outbound.features.integrations === true;
			fillPaperless(p);
			fillHomebox(h);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.integrations.error);
		}
	}

	onMount(load);

	async function savePaperless(event: SubmitEvent) {
		event.preventDefault();
		if (pBusy) return;
		pBusy = true;
		pMessage = null;
		const input: PaperlessSettingsInput = { url: pUrl.trim() };
		if (pToken.trim()) input.token = pToken.trim();
		else if (pRemove) input.token = '';
		try {
			fillPaperless(await api().setPaperlessSettings(input));
			pMessage = { kind: 'ok', text: t.integrations.saved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			pMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			pBusy = false;
		}
	}

	async function saveHomebox(event: SubmitEvent) {
		event.preventDefault();
		if (hBusy) return;
		hBusy = true;
		hMessage = null;
		const input: HomeboxSettingsInput = { url: hUrl.trim(), username: hUser.trim() };
		if (hPassword) input.password = hPassword;
		else if (hRemovePassword) input.password = '';
		if (hToken.trim()) input.token = hToken.trim();
		else if (hRemoveToken) input.token = '';
		try {
			fillHomebox(await api().setHomeboxSettings(input));
			hMessage = { kind: 'ok', text: t.integrations.saved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			hMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			hBusy = false;
		}
	}
</script>

<svelte:head><title>{t.integrations.settingsTitle} · {t.app.name}</title></svelte:head>

<div class="container">
	<h1>{t.integrations.settingsTitle}</h1>
	<p class="muted">{t.integrations.settingsIntro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !paperless || !homebox}
		<StateMessage kind="loading" />
	{:else}
		{#if !switchedOn}
			<p class="notice" role="status" data-testid="integrations-off">
				{t.integrations.settingsOff}
				<a href={resolve('/manage/settings')}>{t.integrations.openSettings}</a>
			</p>
		{/if}

		<form class="card block" onsubmit={savePaperless} novalidate data-testid="paperless-settings">
			<h2>{t.integrations.tabPaperless}</h2>
			<TextField
				id="paperless-url"
				type="url"
				label={t.integrations.address}
				help={t.integrations.addressHelp}
				autocomplete="off"
				bind:value={pUrl}
			/>
			<TextField
				id="paperless-token"
				type="password"
				autocomplete="off"
				label={t.integrations.token}
				help={paperless.token_set
					? `${t.integrations.tokenSet} ${t.integrations.tokenHelp}`
					: t.integrations.tokenHelp}
				bind:value={pToken}
			/>
			{#if paperless.token_set}
				<label class="check">
					<input type="checkbox" bind:checked={pRemove} />
					{t.integrations.removeToken}
				</label>
			{/if}
			{#if pMessage}
				<p
					class={pMessage.kind === 'error' ? 'bad' : 'ok'}
					role={pMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{pMessage.text}
				</p>
			{/if}
			<div>
				<button type="submit" class="btn btn-primary" disabled={pBusy}>
					{pBusy ? t.app.saving : t.integrations.save}
				</button>
			</div>
		</form>

		<form class="card block" onsubmit={saveHomebox} novalidate data-testid="homebox-settings">
			<h2>{t.integrations.tabHomebox}</h2>
			<TextField
				id="homebox-url"
				type="url"
				label={t.integrations.address}
				help={t.integrations.addressHelp}
				autocomplete="off"
				bind:value={hUrl}
			/>
			<TextField
				id="homebox-user"
				label={t.integrations.username}
				autocomplete="off"
				bind:value={hUser}
			/>
			<TextField
				id="homebox-password"
				type="password"
				autocomplete="new-password"
				label={t.integrations.password}
				help={homebox.password_set ? t.integrations.passwordSet : ''}
				bind:value={hPassword}
			/>
			{#if homebox.password_set}
				<label class="check">
					<input type="checkbox" bind:checked={hRemovePassword} />
					{t.integrations.removePassword}
				</label>
			{/if}
			<TextField
				id="homebox-token"
				type="password"
				autocomplete="off"
				label={t.integrations.homeboxToken}
				help={homebox.token_set
					? `${t.integrations.tokenSet} ${t.integrations.homeboxTokenHelp}`
					: t.integrations.homeboxTokenHelp}
				bind:value={hToken}
			/>
			{#if homebox.token_set}
				<label class="check">
					<input type="checkbox" bind:checked={hRemoveToken} />
					{t.integrations.removeToken}
				</label>
			{/if}
			{#if hMessage}
				<p
					class={hMessage.kind === 'error' ? 'bad' : 'ok'}
					role={hMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{hMessage.text}
				</p>
			{/if}
			<div>
				<button type="submit" class="btn btn-primary" disabled={hBusy}>
					{hBusy ? t.app.saving : t.integrations.save}
				</button>
			</div>
		</form>
	{/if}
</div>

<style>
	.block {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 1rem;
		margin: 1rem 0;
	}

	.block h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
