<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type {
		Device,
		HandoverJob,
		HandoverJobRequest,
		HandoverKind,
		HandoverSettings,
		Location,
		PublicUrl
	} from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import {
		bundleRequest,
		bundleTargets,
		jobChanged,
		jobPercent,
		jobSettled
	} from '#lib/handover.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { poll } from '#lib/poll.ts';
	import { session } from '#lib/session.svelte.ts';
	import { formatSize } from '#lib/upload.ts';

	let loadError = $state('');
	let loaded = $state(false);
	let devices = $state<Device[]>([]);
	let locations = $state<Location[]>([]);
	let publicUrl = $state<PublicUrl | null>(null);
	let address = $state('');
	let addressError = $state('');

	let redactBinder = $state(false);
	let cheatSheets = $state(false);
	let bundleTarget = $state('');
	let bundleTargetError = $state('');
	let redactBundle = $state(false);
	let includeReceipts = $state(false);

	let settings = $state<HandoverSettings>({
		household_name: '',
		binder_location: '',
		offline_copy_location: '',
		contacts: '',
		access: '',
		notes: ''
	});
	let settingsBusy = $state(false);
	let settingsNote = $state<{ kind: 'ok' | 'error'; text: string } | null>(null);

	interface Tracker {
		starting: boolean;
		job: HandoverJob | null;
		error: string;
	}
	const blank = (): Tracker => ({ starting: false, job: null, error: '' });
	let trackers = $state<Record<HandoverKind, Tracker>>({
		binder: blank(),
		bundle: blank(),
		continuity: blank()
	});

	const stop = new AbortController();
	onDestroy(() => stop.abort());

	const targets = $derived(bundleTargets(locations, devices));
	const needsAddress = $derived(!!publicUrl && !publicUrl.public_base_url);
	const anyRunning = $derived(
		Object.values(trackers).some((x) => x.starting || x.job?.state === 'running')
	);

	async function load() {
		loadError = '';
		try {
			const [d, l, p, s] = await Promise.all([
				api().devices(),
				api().locations(),
				api().publicUrl(),
				api().handoverSettings()
			]);
			devices = d;
			locations = l;
			publicUrl = p;
			settings = s;
			if (!p.public_base_url && !p.ingress && p.suggested) address = p.suggested;
			loaded = true;
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.handover.loadError);
		}
	}

	onMount(load);

	/** The address to send with a job, or null when one is needed but missing. */
	function baseUrl(): string | undefined | null {
		addressError = '';
		if (!needsAddress) return undefined;
		const a = address.trim();
		if (!a) {
			addressError = t.handover.addressRequired;
			document.getElementById('handover-address')?.focus();
			return null;
		}
		return a;
	}

	async function follow(kind: HandoverKind, job: HandoverJob) {
		try {
			await poll({
				fetch: (signal) => api().handoverJob(job.id, signal),
				done: jobSettled,
				changed: jobChanged,
				onUpdate: (j) => (trackers[kind].job = j),
				signal: stop.signal
			});
		} catch (e) {
			if (!isAbort(e) && !handleUnauthorized(e)) trackers[kind].error = errorMessage(e);
		}
	}

	async function start(kind: HandoverKind, req: HandoverJobRequest) {
		const tr = trackers[kind];
		tr.starting = true;
		tr.error = '';
		tr.job = null;
		try {
			const job = await api().startHandoverJob(req);
			tr.job = job;
			tr.starting = false;
			if (!jobSettled(job)) await follow(kind, job);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.code === 'busy') tr.error = t.handover.busy;
			else tr.error = errorMessage(e);
		} finally {
			tr.starting = false;
		}
	}

	function makeBinder() {
		const base = baseUrl();
		if (base === null) return;
		void start('binder', {
			kind: 'binder',
			redact: redactBinder,
			cheat_sheets: cheatSheets,
			...(base ? { base_url: base } : {})
		});
	}

	function makeBundle(e: SubmitEvent) {
		e.preventDefault();
		bundleTargetError = '';
		const base = baseUrl();
		if (base === null) return;
		const req = bundleRequest(bundleTarget, {
			redact: redactBundle,
			includeReceipts,
			baseUrl: base ?? undefined
		});
		if (!req) {
			bundleTargetError = t.handover.bundleForRequired;
			document.getElementById('bundle-target')?.focus();
			return;
		}
		void start('bundle', req);
	}

	function makeKit() {
		const base = needsAddress ? address.trim() : '';
		void start('continuity', { kind: 'continuity', ...(base ? { base_url: base } : {}) });
	}

	async function saveSettings(e: SubmitEvent) {
		e.preventDefault();
		settingsBusy = true;
		settingsNote = null;
		try {
			settings = await api().setHandoverSettings(settings);
			settingsNote = { kind: 'ok', text: t.handover.settingsSaved };
		} catch (err) {
			if (!handleUnauthorized(err)) settingsNote = { kind: 'error', text: errorMessage(err) };
		} finally {
			settingsBusy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.handover.title} · {t.app.name}</title>
</svelte:head>

{#snippet progress(kind: HandoverKind)}
	{@const tr = trackers[kind]}
	{#if tr.error}<p class="alert" role="alert">{tr.error}</p>{/if}
	<div class="job" role="status" aria-live="polite" data-testid="{kind}-job">
		{#if tr.starting}
			<p>{t.handover.starting}</p>
		{:else if tr.job?.state === 'running'}
			{@const pct = jobPercent(tr.job)}
			<p>
				{tr.job.total
					? fmt(t.handover.runningCount, { done: tr.job.done, total: tr.job.total })
					: t.handover.running}
			</p>
			<progress max="100" value={pct ?? undefined} aria-label={t.handover.running}></progress>
		{:else if tr.job?.state === 'failed'}
			<p class="alert">{fmt(t.handover.failed, { error: tr.job.error ?? '' })}</p>
		{:else if tr.job?.state === 'done' && tr.job.filename}
			<p>
				{fmt(t.handover.ready, { name: tr.job.filename, size: formatSize(tr.job.bytes ?? 0) })}
			</p>
			<p>
				<a
					class="btn btn-primary"
					href={api().handoverFileUrl(tr.job.id)}
					download={tr.job.filename}
					data-testid="{kind}-download"
				>
					{fmt(t.handover.download, { name: tr.job.filename })}
				</a>
			</p>
			<p class="muted small-print">{t.handover.expires}</p>
		{/if}
	</div>
{/snippet}

<div class="container">
	<h1>{t.handover.title}</h1>
	<p class="muted">{t.handover.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !loaded}
		<StateMessage kind="loading" />
	{:else}
		{#if needsAddress}
			<section class="card" aria-labelledby="address-h">
				<h2 id="address-h">{t.handover.addressTitle}</h2>
				<p>{publicUrl?.ingress ? t.handover.addressIngress : t.handover.addressMissing}</p>
				<TextField
					id="handover-address"
					label={t.handover.addressLabel}
					help={t.handover.addressHelp}
					type="url"
					autocomplete="url"
					bind:value={address}
					error={addressError}
				/>
				{#if session.isAdmin}
					<p><a href={resolve('/manage/settings')}>{t.handover.openSettings}</a></p>
				{/if}
			</section>
		{/if}

		{#if !devices.length}
			<StateMessage kind="empty" message={t.handover.noDevices} />
		{:else}
			<section class="card" aria-labelledby="binder-h">
				<h2 id="binder-h">{t.handover.binderTitle}</h2>
				<p class="muted">{t.handover.binderHelp}</p>
				<label class="check">
					<input
						type="checkbox"
						bind:checked={redactBinder}
						aria-describedby="redact-binder-help"
					/>
					<span>{t.handover.redactBinder}</span>
				</label>
				<p class="muted small-print" id="redact-binder-help">{t.handover.redactHelp}</p>
				<label class="check">
					<input
						type="checkbox"
						bind:checked={cheatSheets}
						aria-describedby="cheat-binder-help"
						data-testid="binder-cheat-sheets"
					/>
					<span>{t.handover.cheatSheets}</span>
				</label>
				<p class="muted small-print" id="cheat-binder-help">{t.handover.cheatSheetsHelp}</p>
				<div class="form-actions">
					<button type="button" class="btn btn-primary" disabled={anyRunning} onclick={makeBinder}>
						{t.handover.makeBinder}
					</button>
				</div>
				{@render progress('binder')}
			</section>

			<section class="card" aria-labelledby="bundle-h">
				<h2 id="bundle-h">{t.handover.bundleTitle}</h2>
				<p class="muted">{t.handover.bundleHelp}</p>
				<form onsubmit={makeBundle} novalidate>
					<div class="field">
						<label for="bundle-target">{t.handover.bundleFor}</label>
						<select
							id="bundle-target"
							bind:value={bundleTarget}
							aria-invalid={bundleTargetError ? true : undefined}
							aria-describedby={bundleTargetError ? 'bundle-target-error' : undefined}
						>
							<option value="">{t.handover.bundleChoose}</option>
							{#each [{ g: 'locations', h: t.handover.bundleLocations }, { g: 'devices', h: t.handover.bundleDevices }] as grp (grp.g)}
								{@const opts = targets.filter((o) => o.group === grp.g)}
								{#if opts.length}
									<optgroup label={grp.h}>
										{#each opts as o (o.value)}
											<option value={o.value}>{o.label}</option>
										{/each}
									</optgroup>
								{/if}
							{/each}
						</select>
						{#if bundleTargetError}
							<span class="field-error" id="bundle-target-error">{bundleTargetError}</span>
						{/if}
					</div>
					<label class="check">
						<input
							type="checkbox"
							bind:checked={redactBundle}
							aria-describedby="redact-bundle-help"
						/>
						<span>{t.handover.redactBundle}</span>
					</label>
					<p class="muted small-print" id="redact-bundle-help">{t.handover.redactBundleHelp}</p>
					<label class="check">
						<input type="checkbox" bind:checked={includeReceipts} disabled={redactBundle} />
						<span>{t.handover.includeReceipts}</span>
					</label>
					<div class="form-actions">
						<button type="submit" class="btn btn-primary" disabled={anyRunning}>
							{t.handover.makeBundle}
						</button>
					</div>
				</form>
				{@render progress('bundle')}
			</section>
		{/if}

		<section class="card" aria-labelledby="kit-h">
			<h2 id="kit-h">{t.handover.kitTitle}</h2>
			<p class="muted">{t.handover.kitHelp}</p>
			{#if session.isAdmin}
				<form onsubmit={saveSettings} novalidate>
					<TextField
						id="ho-household"
						label={t.handover.householdName}
						help={t.handover.householdHelp}
						bind:value={settings.household_name}
						maxlength={100}
						autocomplete="off"
					/>
					<TextField
						id="ho-binder"
						label={t.handover.binderLocation}
						bind:value={settings.binder_location}
						maxlength={2000}
						autocomplete="off"
					/>
					<TextField
						id="ho-offline"
						label={t.handover.offlineLocation}
						help={t.handover.offlineHelp}
						bind:value={settings.offline_copy_location}
						maxlength={2000}
						autocomplete="off"
					/>
					<TextField
						id="ho-contacts"
						label={t.handover.contacts}
						help={t.handover.contactsHelp}
						multiline
						bind:value={settings.contacts}
					/>
					<TextField
						id="ho-access"
						label={t.handover.access}
						help={t.handover.accessHelp}
						multiline
						bind:value={settings.access}
					/>
					<TextField
						id="ho-notes"
						label={t.handover.notes}
						help={t.handover.noSecrets}
						multiline
						bind:value={settings.notes}
					/>
					{#if settingsNote}
						<p
							class={settingsNote.kind === 'ok' ? 'notice' : 'alert'}
							role={settingsNote.kind === 'ok' ? 'status' : 'alert'}
						>
							{settingsNote.text}
						</p>
					{/if}
					<div class="form-actions">
						<button type="submit" class="btn" disabled={settingsBusy}>
							{t.handover.saveSettings}
						</button>
						<button type="button" class="btn btn-primary" disabled={anyRunning} onclick={makeKit}>
							{t.handover.makeKit}
						</button>
					</div>
				</form>
				{@render progress('continuity')}
			{:else}
				<p>{t.handover.kitAdminOnly}</p>
			{/if}
		</section>
	{/if}
</div>

<style>
	.card {
		margin-top: 1rem;
	}

	h2 {
		font-size: 1.2rem;
	}

	.job {
		margin-top: 1rem;
	}

	progress {
		width: 100%;
		max-width: 28rem;
		accent-color: var(--mh-honey);
	}

	.small-print {
		font-size: 0.9rem;
		margin-top: -0.25rem;
	}

	select {
		max-width: 100%;
	}
</style>
