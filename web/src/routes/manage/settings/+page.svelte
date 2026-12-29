<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { BackupCreated, ExportStatus, PublicUrl } from '#lib/api/types.ts';
	import { isAbort } from '#lib/api/index.ts';
	import { poll } from '#lib/poll.ts';
	import { formatSize } from '#lib/upload.ts';
	import LanReaderSettings from '#lib/components/LanReaderSettings.svelte';
	import ShareLinkSettings from '#lib/components/ShareLinkSettings.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { appRoot, baseUrlProblem, initialBaseUrl } from '#lib/stickers.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	const LANGS = Object.keys(t.languages) as (keyof typeof t.languages)[];
	/** Features that exist; the others are reserved switches. */
	const AVAILABLE = new Set([
		'ai',
		'url_import',
		'notifications',
		'email_import',
		'finder',
		'link_check',
		'sign_in',
		'integrations',
		'recall',
		'webdav_sync'
	]);

	let loaded = $state(false);
	let error = $state('');

	let languages = $state<string[]>([]);
	let langBusy = $state(false);
	let langError = $state('');
	let langNotice = $state('');

	let features = $state<Record<string, boolean>>({});
	let allowPrivate = $state(false);
	let allowAggregators = $state(true);
	let outBusy = $state(false);
	let outError = $state('');
	let outNotice = $state('');

	let publicUrl = $state<PublicUrl | null>(null);
	let address = $state('');
	let addrSubmitted = $state(false);
	let addrBusy = $state(false);
	let addrError = $state('');
	let addrNotice = $state('');

	let exportStatus = $state<ExportStatus | null>(null);
	let exportError = $state('');
	let exportPrivate = $state(false);
	let backup = $state<BackupCreated | null>(null);
	let backupBusy = $state(false);
	let backupError = $state('');
	const stop = new AbortController();
	onDestroy(() => stop.abort());

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

	/** Follows a running export until it finishes. */
	async function followExport() {
		try {
			exportStatus = await poll({
				fetch: () => api().exportStatus(),
				done: (s) => !s.running,
				onUpdate: (s) => (exportStatus = s),
				signal: stop.signal
			});
		} catch (err) {
			if (!isAbort(err) && !handleUnauthorized(err)) exportError = errorMessage(err);
		}
	}

	async function startExport() {
		exportError = '';
		try {
			exportStatus = await api().startExport({ include_private_annotations: exportPrivate });
			if (exportStatus.running) void followExport();
		} catch (err) {
			if (!handleUnauthorized(err)) exportError = errorMessage(err);
		}
	}

	async function createBackup() {
		backupError = '';
		backup = null;
		backupBusy = true;
		try {
			backup = await api().createBackup();
		} catch (err) {
			if (!handleUnauthorized(err)) backupError = errorMessage(err);
		} finally {
			backupBusy = false;
		}
	}

	/** What to offer when no address is saved (never an Ingress one). */
	const suggestion = $derived(
		publicUrl && !publicUrl.public_base_url
			? initialBaseUrl({
					saved: null,
					suggested: publicUrl.suggested,
					ingress: publicUrl.ingress,
					browserRoot: appRoot(location.href, resolve('/'))
				})
			: ''
	);
	const addrProblem = $derived(address.trim() ? baseUrlProblem(address) : null);
	const addrFieldError = $derived(
		addrSubmitted && addrProblem
			? addrProblem === 'ingress'
				? t.stickers.addressIngressInvalid
				: t.stickers.addressInvalid
			: ''
	);

	async function saveAddress(e: SubmitEvent) {
		e.preventDefault();
		addrSubmitted = true;
		addrNotice = '';
		addrError = '';
		if (addrProblem) {
			document.getElementById('public-url')?.focus();
			return;
		}
		addrBusy = true;
		try {
			publicUrl = await api().setPublicUrl(address.trim() || null);
			address = publicUrl.public_base_url ?? '';
			addrNotice = publicUrl.public_base_url ? t.settings.addressSaved : t.settings.addressCleared;
			addrSubmitted = false;
		} catch (err) {
			if (!handleUnauthorized(err)) addrError = errorMessage(err);
		} finally {
			addrBusy = false;
		}
	}

	async function load() {
		error = '';
		try {
			const [l, o, p, x] = await Promise.all([
				api().languages(),
				api().outboundSettings(),
				api().publicUrl(),
				api().exportStatus()
			]);
			exportStatus = x;
			exportPrivate = x.include_private_annotations ?? false;
			if (x.running) void followExport();
			publicUrl = p;
			address = p.public_base_url ?? '';
			languages = l.languages;
			features = o.features;
			allowPrivate = o.allow_private_network_imports;
			allowAggregators = o.allow_aggregator_imports;
			loaded = true;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		}
	}

	onMount(() => {
		void load();
	});

	/** Codes stored that the picker does not list stay selected and shown. */
	const extraLangs = $derived(languages.filter((l) => !(LANGS as string[]).includes(l)));

	async function saveLanguages(e: SubmitEvent) {
		e.preventDefault();
		langNotice = '';
		langError = '';
		if (!languages.length) {
			langError = t.settings.languageRequired;
			return;
		}
		langBusy = true;
		try {
			languages = (await api().setLanguages(languages)).languages;
			langNotice = t.settings.languagesSaved;
		} catch (err) {
			if (!handleUnauthorized(err)) langError = errorMessage(err);
		} finally {
			langBusy = false;
		}
	}

	async function saveOutbound(e: SubmitEvent) {
		e.preventDefault();
		outNotice = '';
		outError = '';
		outBusy = true;
		try {
			const s = await api().setOutboundSettings({
				features,
				allow_private_network_imports: allowPrivate,
				allow_aggregator_imports: allowAggregators
			});
			features = s.features;
			allowPrivate = s.allow_private_network_imports;
			allowAggregators = s.allow_aggregator_imports;
			outNotice = t.settings.outboundSaved;
		} catch (err) {
			if (!handleUnauthorized(err)) outError = errorMessage(err);
		} finally {
			outBusy = false;
		}
	}

	/** Available switches first. */
	const featureOrder = $derived(
		Object.keys(features).sort((a, b) => Number(AVAILABLE.has(b)) - Number(AVAILABLE.has(a)))
	);
	const featureLabel = (k: string) => (t.settings.features as Record<string, string>)[k] ?? k;
	const featureHelp = (k: string) => (t.settings.featureHelp as Record<string, string>)[k] ?? '';
</script>

<svelte:head>
	<title>{t.settings.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.settings.title}</h1>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !loaded}
		<StateMessage kind="loading" />
	{:else}
		<section class="section first" aria-labelledby="lang-h">
			<h2 id="lang-h">{t.settings.languagesTitle}</h2>
			<form class="card" onsubmit={saveLanguages} novalidate>
				<fieldset aria-describedby="lang-help">
					<legend class="visually-hidden">{t.settings.languagesTitle}</legend>
					<p class="muted" id="lang-help">{t.settings.languagesHelp}</p>
					<div class="langs">
						{#each [...LANGS, ...extraLangs] as code (code)}
							<label class="lang">
								<input type="checkbox" value={code} bind:group={languages} />
								<span>{(t.languages as Record<string, string>)[code] ?? code}</span>
							</label>
						{/each}
					</div>
				</fieldset>
				{#if langError}<p class="alert" role="alert">{langError}</p>{/if}
				{#if langNotice}<p class="notice" role="status">{langNotice}</p>{/if}
				<button type="submit" class="btn btn-primary" disabled={langBusy}>
					{langBusy ? t.app.saving : t.settings.saveLanguages}
				</button>
			</form>
		</section>

		<section class="section" aria-labelledby="addr-h">
			<h2 id="addr-h">{t.settings.addressTitle}</h2>
			<form class="card" onsubmit={saveAddress} novalidate>
				<p class="muted">{t.settings.addressHelp}</p>
				{#if publicUrl?.ingress}
					<p class="warning">{t.stickers.addressIngress}</p>
				{/if}
				<TextField
					id="public-url"
					label={t.settings.addressLabel}
					type="url"
					bind:value={address}
					error={addrFieldError}
					autocomplete="off"
					spellcheck="false"
					placeholder="https://manuals.example.com"
				/>
				{#if suggestion && !address.trim()}
					<button type="button" class="btn small suggest" onclick={() => (address = suggestion)}>
						{fmt(t.settings.addressSuggest, { url: suggestion })}
					</button>
				{/if}
				{#if addrError}<p class="alert" role="alert">{addrError}</p>{/if}
				{#if addrNotice}<p class="notice" role="status">{addrNotice}</p>{/if}
				<button type="submit" class="btn btn-primary" disabled={addrBusy}>
					{addrBusy ? t.app.saving : t.settings.saveAddress}
				</button>
			</form>
		</section>

		<section class="section" aria-labelledby="out-h">
			<h2 id="out-h">{t.settings.outboundTitle}</h2>
			<form class="card" onsubmit={saveOutbound} novalidate>
				<p class="muted">{t.settings.outboundIntro}</p>
				<ul class="switches">
					{#each featureOrder as k (k)}
						{@const available = AVAILABLE.has(k)}
						<li>
							<label class="check">
								<input
									type="checkbox"
									bind:checked={features[k]}
									disabled={!available && !features[k]}
									aria-describedby="feat-{k}-help"
								/>
								<span>
									<strong>{featureLabel(k)}</strong>
									{#if !available}<span class="badge">{t.settings.reserved}</span>{/if}
								</span>
							</label>
							<span class="help muted" id="feat-{k}-help">{featureHelp(k)}</span>
						</li>
					{/each}
					<li>
						<label class="check">
							<input type="checkbox" bind:checked={allowPrivate} aria-describedby="private-help" />
							<strong>{t.settings.allowPrivate}</strong>
						</label>
						<span class="help muted" id="private-help">{t.settings.allowPrivateHelp}</span>
					</li>
					<li>
						<label class="check">
							<input
								type="checkbox"
								bind:checked={allowAggregators}
								aria-describedby="aggregator-help"
							/>
							<strong>{t.settings.allowAggregators}</strong>
						</label>
						<span class="help muted" id="aggregator-help">{t.settings.allowAggregatorsHelp}</span>
					</li>
				</ul>
				{#if outError}<p class="alert" role="alert">{outError}</p>{/if}
				{#if outNotice}<p class="notice" role="status">{outNotice}</p>{/if}
				<div class="form-actions">
					<button type="submit" class="btn btn-primary" disabled={outBusy}>
						{outBusy ? t.app.saving : t.settings.saveOutbound}
					</button>
					<a href={resolve('/manage/ledger')}>{t.settings.ledgerLink}</a>
				</div>
			</form>
		</section>

		<LanReaderSettings />

		<ShareLinkSettings />

		<section class="section" aria-labelledby="own-h">
			<h2 id="own-h">{t.settings.ownershipTitle}</h2>
			<div class="card">
				<p class="muted">{t.settings.backupHelp}</p>
				{#if backupError}<p class="alert" role="alert">{backupError}</p>{/if}
				<div class="form-actions">
					<button
						type="button"
						class="btn btn-primary"
						disabled={backupBusy}
						onclick={createBackup}
					>
						{backupBusy ? t.settings.creatingBackup : t.settings.createBackup}
					</button>
				</div>
				{#if backup}
					<div class="notice" role="status">
						<p>
							{fmt(t.settings.backupReady, {
								documents: backup.manifest.documents,
								size: formatSize(backup.bytes)
							})}
						</p>
						<p>
							<a class="download" href={api().backupUrl(backup.id)} download={backup.filename}>
								{fmt(t.settings.downloadBackup, { name: backup.filename })}
							</a>
						</p>
						<p class="muted">{t.settings.backupExpires}</p>
					</div>
				{/if}
			</div>
			<div class="card export">
				<p class="muted">{t.settings.exportHelp}</p>
				<p role="status" data-testid="export-status">
					{#if exportStatus?.running}
						{t.settings.exportRunning}
					{:else if exportStatus?.last_error}
						{fmt(t.settings.exportFailed, { error: exportStatus.last_error })}
					{:else if exportStatus?.last_success_at}
						{fmt(t.settings.exportDone, {
							when: when(exportStatus.last_success_at),
							documents: exportStatus.last_report?.documents ?? 0,
							pages: exportStatus.last_report?.pages ?? 0
						})}
					{:else}
						{t.settings.exportNever}
					{/if}
				</p>
				{#if exportError}<p class="alert" role="alert">{exportError}</p>{/if}
				<label class="check">
					<input
						type="checkbox"
						bind:checked={exportPrivate}
						aria-describedby="export-private-help"
						data-testid="export-private"
					/>
					<span>{t.settings.exportPrivate}</span>
				</label>
				<p class="help muted" id="export-private-help">{t.settings.exportPrivateHelp}</p>
				<button type="button" class="btn" disabled={exportStatus?.running} onclick={startExport}>
					{t.settings.startExport}
				</button>
			</div>
		</section>
	{/if}
</div>

<style>
	.first {
		margin-top: 1rem;
	}

	fieldset {
		border: none;
		margin: 0 0 1rem;
		padding: 0;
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
		overflow-wrap: normal;
		font-size: 0.95rem;
		padding-right: 0.4rem;
	}

	.lang:has(input:checked) {
		border-color: var(--mh-text);
		background: var(--mh-honey-soft);
	}

	.switches {
		list-style: none;
		margin: 0 0 1rem;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.switches li {
		display: flex;
		flex-direction: column;
	}

	.switches .help {
		margin-left: 1.95rem;
		font-size: 0.9rem;
	}

	.warning {
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
		margin: 0 0 1rem;
		border: 1px solid var(--mh-honey-line);
		border-left-width: 4px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.suggest {
		display: block;
		margin: -0.5rem 0 1rem;
		min-height: 2.75rem;
		max-width: 100%;
		overflow-wrap: anywhere;
		text-align: left;
	}

	.export {
		margin-top: 1rem;
	}

	.download {
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
		overflow-wrap: anywhere;
		font-weight: 600;
	}

	.notice p {
		margin: 0.25rem 0;
	}

	.form-actions a {
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
	}
</style>
