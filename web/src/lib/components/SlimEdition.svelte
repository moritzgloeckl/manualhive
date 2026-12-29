<script lang="ts">
	import { onDestroy } from 'svelte';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type { SlimJob } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { jobPercent } from '#lib/handover.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { languageName } from '#lib/languages.ts';
	import { poll } from '#lib/poll.ts';
	import {
		languageChoices,
		slimChanged,
		slimRequest,
		slimSettled,
		slimSummary
	} from '#lib/slim.ts';
	import { formatSize } from '#lib/upload.ts';

	// Slim edition of one device: options (languages, leave out
	// safety pages), progress, download. Anyone who can see the device may
	// make one (readers too); the server picks only documents they can see.

	let { deviceId }: { deviceId: number } = $props();

	let open = $state(false);
	let household = $state<string[] | null>(null);
	let loadError = $state('');
	let chosen = $state<string[]>([]);
	let leaveOutSafety = $state(false);
	let languagesError = $state('');
	let starting = $state(false);
	let job = $state<SlimJob | null>(null);
	let error = $state('');

	const stop = new AbortController();
	onDestroy(() => stop.abort());

	const choices = $derived(languageChoices(household ?? []));
	const running = $derived(starting || job?.state === 'running');

	async function load() {
		loadError = '';
		try {
			household = (await api().languages()).languages;
			chosen = languageChoices(household);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.slim.loadError);
		}
	}

	function toggle() {
		open = !open;
		if (open && household === null) void load();
	}

	async function follow(started: SlimJob) {
		try {
			await poll({
				fetch: (signal) => api().slimJob(started.id, signal),
				done: slimSettled,
				changed: slimChanged,
				onUpdate: (j) => (job = j),
				signal: stop.signal
			});
		} catch (e) {
			if (!isAbort(e) && !handleUnauthorized(e)) error = errorMessage(e);
		}
	}

	async function make(e: SubmitEvent) {
		e.preventDefault();
		languagesError = '';
		error = '';
		const req = slimRequest(chosen, household ?? [], leaveOutSafety);
		if (!req) {
			languagesError = t.slim.languagesRequired;
			document.getElementById(`slim-${deviceId}-lang-0`)?.focus();
			return;
		}
		starting = true;
		job = null;
		try {
			const started = await api().startSlim(deviceId, req);
			job = started;
			starting = false;
			if (!slimSettled(started)) await follow(started);
		} catch (err) {
			if (handleUnauthorized(err)) return;
			if (err instanceof ApiError && err.code === 'busy') error = t.slim.busy;
			else if (err instanceof ApiError && err.code === 'rate_limited') error = t.slim.rateLimited;
			else if (err instanceof ApiError && err.code === 'nothing_to_include') error = t.slim.nothing;
			else error = errorMessage(err);
		} finally {
			starting = false;
		}
	}
</script>

<section class="card" aria-labelledby="slim-{deviceId}-h" data-testid="slim-card">
	<h2 id="slim-{deviceId}-h">{t.slim.title}</h2>
	<p class="muted small">{t.slim.help}</p>
	<button
		type="button"
		class="btn"
		aria-expanded={open}
		aria-controls="slim-{deviceId}-options"
		onclick={toggle}
		data-testid="slim-open"
	>
		{open ? t.slim.close : t.slim.open}
	</button>
	{#if open}
		<div id="slim-{deviceId}-options" class="options">
			{#if loadError}
				<StateMessage kind="error" message={loadError} onretry={load} />
			{:else if household === null}
				<StateMessage kind="loading" />
			{:else}
				<form onsubmit={make} novalidate data-testid="slim-form">
					<fieldset
						class="langs"
						aria-describedby="slim-{deviceId}-lang-help{languagesError
							? ` slim-${deviceId}-lang-error`
							: ''}"
					>
						<legend>{t.slim.languages}</legend>
						<p id="slim-{deviceId}-lang-help" class="muted small">{t.slim.languagesHelp}</p>
						{#each choices as code, i (code)}
							<label class="check">
								<input
									id="slim-{deviceId}-lang-{i}"
									type="checkbox"
									value={code}
									bind:group={chosen}
									aria-invalid={languagesError ? 'true' : undefined}
								/>
								<span>{languageName(code)}</span>
							</label>
						{/each}
						{#if languagesError}
							<p id="slim-{deviceId}-lang-error" class="field-error" role="alert">
								{languagesError}
							</p>
						{/if}
					</fieldset>
					<label class="check safety">
						<input type="checkbox" bind:checked={leaveOutSafety} data-testid="slim-safety" />
						<span>
							<strong>{t.slim.leaveOutSafety}</strong><br />
							<span class="muted small">{t.slim.leaveOutSafetyHelp}</span>
						</span>
					</label>
					<button type="submit" class="btn btn-primary" disabled={running} data-testid="slim-make">
						{t.slim.make}
					</button>
				</form>
			{/if}
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			<div class="job" role="status" aria-live="polite" data-testid="slim-job">
				{#if starting}
					<p>{t.slim.starting}</p>
				{:else if job?.state === 'running'}
					{@const pct = jobPercent(job)}
					<p>
						{job.total
							? fmt(t.slim.runningCount, { done: job.done, total: job.total })
							: t.slim.running}
					</p>
					<progress max="100" value={pct ?? undefined} aria-label={t.slim.running}></progress>
				{:else if job?.state === 'failed'}
					<p class="alert">{fmt(t.slim.failed, { error: job.error ?? '' })}</p>
				{:else if job?.state === 'done' && job.filename}
					<p>
						{fmt(t.slim.ready, {
							name: job.filename,
							pages: job.result?.total_pages ?? 0,
							size: formatSize(job.bytes ?? 0)
						})}
					</p>
					{#if job.result}
						<ul class="summary" data-testid="slim-summary">
							{#each slimSummary(job.result) as line, i (i)}
								<li>{line}</li>
							{/each}
						</ul>
					{/if}
					<p>
						<a
							class="btn btn-primary"
							href={api().slimFileUrl(job.id)}
							download={job.filename}
							data-testid="slim-download"
						>
							{t.slim.download}
						</a>
					</p>
					<p class="muted small">{t.slim.expires}</p>
				{/if}
			</div>
		</div>
	{/if}
</section>

<style>
	.small {
		font-size: 0.9rem;
	}

	.options {
		margin-top: 0.75rem;
	}

	.langs {
		border: 0;
		margin: 0 0 0.5rem;
		padding: 0;
	}

	.langs legend {
		font-weight: 600;
		padding: 0;
		margin-bottom: 0.2rem;
	}

	.langs p {
		margin: 0 0 0.25rem;
	}

	.safety {
		align-items: flex-start;
		margin: 0 0 0.75rem;
	}

	.safety input {
		margin-top: 0.2rem;
	}

	.summary {
		margin: 0 0 0.75rem;
		padding-left: 1.2rem;
	}

	progress {
		width: 100%;
	}

	.job p {
		overflow-wrap: anywhere;
	}
</style>
