<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { LanReaderView } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { splitLines } from '#lib/offline.ts';

	// LAN-trusted reader mode (admins): on/off, the home network's ranges
	// and extra host names. The server validates every range.

	let view = $state<LanReaderView | null>(null);
	let loadError = $state('');
	let enabled = $state(false);
	let ranges = $state('');
	let hosts = $state('');
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');

	function show(v: LanReaderView) {
		view = v;
		enabled = v.enabled;
		ranges = v.ranges.join('\n');
		hosts = v.hosts.join('\n');
	}

	async function load() {
		loadError = '';
		try {
			show(await api().lanReader());
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.settings.lanError);
		}
	}

	onMount(() => {
		void load();
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		error = '';
		notice = '';
		const list = splitLines(ranges);
		if (enabled && !list.length) {
			error = t.settings.lanRangeRequired;
			document.getElementById('lan-ranges')?.focus();
			return;
		}
		busy = true;
		try {
			show(await api().setLanReader({ enabled, ranges: list, hosts: splitLines(hosts) }));
			notice = t.settings.lanSaved;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="section" aria-labelledby="lan-h">
	<h2 id="lan-h">{t.settings.lanTitle}</h2>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !view}
		<StateMessage kind="loading" />
	{:else}
		<form class="card" onsubmit={save} novalidate data-testid="lan-settings">
			<p class="muted">{t.settings.lanIntro}</p>
			<label class="check">
				<input type="checkbox" bind:checked={enabled} />
				<strong>{t.settings.lanEnable}</strong>
			</label>
			<div class="field">
				<label for="lan-ranges">{t.settings.lanRanges}</label>
				<textarea
					id="lan-ranges"
					rows="3"
					bind:value={ranges}
					spellcheck="false"
					autocomplete="off"
					aria-describedby="lan-ranges-help"
					placeholder="192.168.1.0/24"></textarea>
				<p class="help muted" id="lan-ranges-help">{t.settings.lanRangesHelp}</p>
			</div>
			<div class="field">
				<label for="lan-hosts">{t.settings.lanHosts}</label>
				<textarea
					id="lan-hosts"
					rows="2"
					bind:value={hosts}
					spellcheck="false"
					autocomplete="off"
					aria-describedby="lan-hosts-help"></textarea>
				<p class="help muted" id="lan-hosts-help">{t.settings.lanHostsHelp}</p>
			</div>
			<p class="muted" data-testid="lan-you">
				{fmt(t.settings.lanYou, { address: view.your_address })}
				{view.ranges.length
					? view.you_are_inside
						? t.settings.lanYouInside
						: t.settings.lanYouOutside
					: ''}
			</p>
			{#each view.warnings as w (w)}
				<p class="warning">{w}</p>
			{/each}
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice}<p class="notice" role="status">{notice}</p>{/if}
			<button type="submit" class="btn btn-primary" disabled={busy}>
				{busy ? t.app.saving : t.settings.lanSave}
			</button>
		</form>
	{/if}
</section>

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		margin: 1rem 0;
	}

	.field label {
		font-weight: 600;
	}

	textarea {
		font: inherit;
		font-family: var(--mh-mono);
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-surface);
		color: var(--mh-text);
		resize: vertical;
	}

	/* `font: inherit` above would undo the global 16px rule for phones. */
	@media (pointer: coarse), (max-width: 899.98px) {
		textarea {
			font-size: max(16px, 1rem);
		}
	}

	.help {
		margin: 0;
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
</style>
