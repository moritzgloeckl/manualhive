<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { FinderAdapter, FinderSettings, FinderSettingsInput } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	interface AdapterRow {
		label: string;
		brands: string;
		url: string;
		enabled: boolean;
	}

	let settings = $state<FinderSettings | null>(null);
	let switchedOn = $state(true);
	let loadError = $state('');
	let saving = $state(false);
	let message = $state<{ kind: 'ok' | 'error'; text: string } | null>(null);

	let gs1 = $state('');
	let adapters = $state<AdapterRow[]>([]);
	let beagleUrl = $state('');
	let beagleToken = $state('');
	let removeBeagleToken = $state(false);
	let eprelUrl = $state('');
	let eprelKey = $state('');
	let removeEprelKey = $state(false);

	function fill(s: FinderSettings) {
		settings = s;
		gs1 = s.gs1_resolver;
		adapters = s.adapters.map((a) => ({
			label: a.label,
			brands: a.brands.join(', '),
			url: a.url,
			enabled: a.enabled
		}));
		beagleUrl = s.manual_beagle_url ?? '';
		eprelUrl = s.eprel_url;
		beagleToken = '';
		eprelKey = '';
		removeBeagleToken = false;
		removeEprelKey = false;
	}

	async function load() {
		loadError = '';
		try {
			const [s, outbound] = await Promise.all([api().finderSettings(), api().outboundSettings()]);
			switchedOn = outbound.features.finder === true;
			fill(s);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.finderSettings.error);
		}
	}

	onMount(load);

	function addAdapter() {
		adapters.push({ label: '', brands: '', url: '', enabled: true });
	}

	function removeAdapter(i: number) {
		adapters.splice(i, 1);
	}

	async function save(event: SubmitEvent) {
		event.preventDefault();
		if (saving) return;
		saving = true;
		message = null;
		const list: FinderAdapter[] = adapters.map((a) => ({
			label: a.label.trim(),
			brands: a.brands
				.split(',')
				.map((b) => b.trim())
				.filter(Boolean),
			url: a.url.trim(),
			enabled: a.enabled
		}));
		const input: FinderSettingsInput = {
			gs1_resolver: gs1.trim(),
			adapters: list,
			manual_beagle_url: beagleUrl.trim(),
			eprel_url: eprelUrl.trim()
		};
		if (beagleToken.trim()) input.manual_beagle_token = beagleToken.trim();
		else if (removeBeagleToken) input.manual_beagle_token = '';
		if (eprelKey.trim()) input.eprel_key = eprelKey.trim();
		else if (removeEprelKey) input.eprel_key = '';
		try {
			fill(await api().setFinderSettings(input));
			message = { kind: 'ok', text: t.finderSettings.saved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			message = { kind: 'error', text: errorMessage(e) };
		} finally {
			saving = false;
		}
	}
</script>

<svelte:head><title>{t.finderSettings.title} · Manual Hive</title></svelte:head>

<div class="container">
	<h1>{t.finderSettings.title}</h1>
	<p class="muted">{t.finderSettings.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !settings}
		<StateMessage kind="loading" />
	{:else}
		{#if !switchedOn}
			<p class="notice" role="status" data-testid="finder-settings-off">
				{t.finderSettings.switchedOff}
				<a href={resolve('/manage/settings')}>{t.settings.title}</a>
			</p>
		{/if}
		<form onsubmit={save} novalidate data-testid="finder-settings">
			<section class="card block" aria-labelledby="gs1-h">
				<h2 id="gs1-h">{t.finderSettings.gs1Title}</h2>
				<TextField
					id="finder-gs1"
					type="url"
					label={t.finderSettings.gs1Resolver}
					help={t.finderSettings.gs1Help}
					bind:value={gs1}
				/>
			</section>

			<section class="card block" aria-labelledby="adapters-h">
				<h2 id="adapters-h">{t.finderSettings.adaptersTitle}</h2>
				<p class="muted">{t.finderSettings.adaptersHelp}</p>
				{#if adapters.length === 0}
					<p class="muted" data-testid="finder-no-adapters">{t.finderSettings.noAdapters}</p>
				{/if}
				{#each adapters as adapter, i (i)}
					<fieldset class="adapter" data-testid="finder-adapter">
						<legend>{adapter.label || `#${i + 1}`}</legend>
						<TextField
							id="adapter-{i}-label"
							label={t.finderSettings.adapterLabel}
							bind:value={adapter.label}
						/>
						<TextField
							id="adapter-{i}-brands"
							label={t.finderSettings.adapterBrands}
							bind:value={adapter.brands}
						/>
						<TextField
							id="adapter-{i}-url"
							type="url"
							label={t.finderSettings.adapterUrl}
							bind:value={adapter.url}
						/>
						<label class="check">
							<input type="checkbox" bind:checked={adapter.enabled} />
							{t.finderSettings.adapterEnabled}
						</label>
						<button type="button" class="btn" onclick={() => removeAdapter(i)}>
							{fmt(t.finderSettings.removeAdapter, { name: adapter.label || `#${i + 1}` })}
						</button>
					</fieldset>
				{/each}
				<button type="button" class="btn" onclick={addAdapter} data-testid="finder-add-adapter">
					{t.finderSettings.addAdapter}
				</button>
			</section>

			<section class="card block" aria-labelledby="beagle-h">
				<h2 id="beagle-h">{t.finderSettings.beagleTitle}</h2>
				<TextField
					id="finder-beagle-url"
					type="url"
					label={t.finderSettings.beagleUrl}
					help={t.finderSettings.beagleHelp}
					bind:value={beagleUrl}
				/>
				<TextField
					id="finder-beagle-token"
					type="password"
					autocomplete="off"
					label={t.finderSettings.beagleToken}
					help={settings.manual_beagle_token_set ? t.finderSettings.secretSet : ''}
					bind:value={beagleToken}
				/>
				{#if settings.manual_beagle_token_set}
					<label class="check">
						<input type="checkbox" bind:checked={removeBeagleToken} />
						{t.finderSettings.secretRemove}
					</label>
				{/if}
			</section>

			<section class="card block" aria-labelledby="eprel-h">
				<h2 id="eprel-h">{t.finderSettings.eprelTitle}</h2>
				<p class="muted">{t.finderSettings.eprelHelp}</p>
				<TextField
					id="finder-eprel-url"
					type="url"
					label={t.finderSettings.eprelUrl}
					bind:value={eprelUrl}
				/>
				<TextField
					id="finder-eprel-key"
					type="password"
					autocomplete="off"
					label={t.finderSettings.eprelKey}
					help={settings.eprel_key_set ? t.finderSettings.secretSet : ''}
					bind:value={eprelKey}
				/>
				{#if settings.eprel_key_set}
					<label class="check">
						<input type="checkbox" bind:checked={removeEprelKey} />
						{t.finderSettings.secretRemove}
					</label>
				{/if}
			</section>

			{#if message}
				<p
					class={message.kind === 'error' ? 'bad' : 'ok'}
					role={message.kind === 'error' ? 'alert' : 'status'}
					data-testid="finder-settings-message"
				>
					{message.text}
				</p>
			{/if}
			<button
				type="submit"
				class="btn btn-primary"
				disabled={saving}
				data-testid="finder-settings-save"
			>
				{t.finderSettings.save}
			</button>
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

	.block > p {
		margin: 0;
	}

	.adapter {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 0.75rem;
		margin: 0;
		min-width: 0;
	}

	.adapter .btn {
		align-self: flex-start;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
