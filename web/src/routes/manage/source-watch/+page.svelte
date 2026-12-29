<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { SourceWatchItem, SourceWatchList } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let list = $state<SourceWatchList | null>(null);
	let loadError = $state('');
	/** Per document: a running action and its answer. */
	let busy = $state<Record<number, string>>({});
	let notes = $state<
		Record<number, { kind: 'ok' | 'error'; text: string; existing?: number | null }>
	>({});

	let interval = $state(7);
	let intervalBusy = $state(false);
	let intervalNote = $state<{ kind: 'ok' | 'error'; text: string } | null>(null);

	const open = (i: SourceWatchItem) => !!i.check?.finding && !i.check.dismissed;
	const findings = $derived(list ? list.items.filter(open) : []);
	const others = $derived(list ? list.items.filter((i) => !open(i)) : []);

	async function load() {
		loadError = '';
		try {
			list = await api().sourceWatch();
			interval = list.interval_days;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.sourceWatch.error);
		}
	}

	onMount(load);

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

	async function act(id: number, kind: 'check' | 'dismiss' | 'import') {
		if (busy[id]) return;
		busy[id] = kind;
		delete notes[id];
		try {
			if (kind === 'check') {
				const c = await api().checkSource(id);
				notes[id] = {
					kind: 'ok',
					text: fmt(t.sourceWatch.checked, {
						outcome: c.last_outcome ? t.sourceWatch.outcome[c.last_outcome] : ''
					})
				};
			} else if (kind === 'dismiss') {
				await api().dismissSource(id);
			} else {
				const r = await api().importRevision(id);
				notes[r.document.id] = {
					kind: 'ok',
					text: r.same_content ? t.sourceWatch.sameContent : t.sourceWatch.imported
				};
			}
			await load();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.code === 'same_content') {
				notes[id] = {
					kind: 'error',
					text: t.sourceWatch.alreadyInLibrary,
					existing: e.documentId
				};
			} else if (e instanceof ApiError && e.code === 'check_queued') {
				notes[id] = { kind: 'error', text: t.sourceWatch.checkQueued };
			} else {
				notes[id] = { kind: 'error', text: errorMessage(e) };
			}
		} finally {
			delete busy[id];
		}
	}

	async function saveInterval(event: SubmitEvent) {
		event.preventDefault();
		if (intervalBusy) return;
		intervalBusy = true;
		intervalNote = null;
		try {
			const s = await api().setSourceWatchSettings({ interval_days: Number(interval) });
			interval = s.interval_days;
			if (list) list.interval_days = s.interval_days;
			intervalNote = { kind: 'ok', text: t.sourceWatch.intervalSaved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			intervalNote = { kind: 'error', text: errorMessage(e) };
		} finally {
			intervalBusy = false;
		}
	}
</script>

<svelte:head><title>{t.sourceWatch.title} · {t.app.name}</title></svelte:head>

{#snippet item(i: SourceWatchItem)}
	{@const c = i.check}
	<li class="item" data-testid="watch-item" data-doc={i.document_id}>
		<div class="head">
			<a class="title" href={resolve('/view/[doc]', { doc: String(i.document_id) })}>{i.title}</a>
			{#if i.devices.length}
				<span class="muted small">{i.devices.map((d) => d.name).join(', ')}</span>
			{/if}
		</div>
		{#if c?.finding === 'removed' && !c.dismissed}
			<p class="finding removed" data-testid="watch-finding">
				<strong>{t.sourceWatch.removedTitle}.</strong>
				{t.sourceWatch.removedHelp}
			</p>
		{:else if c?.finding === 'new_revision' && !c.dismissed}
			<p class="finding revision" data-testid="watch-finding">
				<strong>{t.sourceWatch.newRevisionTitle}.</strong>
				{t.sourceWatch.newRevisionHelp}
			</p>
		{/if}
		<p class="meta small">
			<span class="url">{i.source_url}</span>
			<span>
				{#if c?.last_checked}
					{fmt(t.sourceWatch.lastChecked, { date: when(c.last_checked) })}
					·
					<span data-testid="watch-outcome">
						{c.last_outcome ? t.sourceWatch.outcome[c.last_outcome] : ''}
					</span>{#if c.finding && c.dismissed}
						· {t.sourceWatch.dismissed}{/if}
				{:else}
					{t.sourceWatch.notChecked}
				{/if}
			</span>
			{#if c?.message && (c.last_outcome === 'skipped' || c.last_outcome === 'error')}
				<span class="muted">{c.message}</span>
			{/if}
		</p>
		{#if session.canEdit}
			<div class="form-actions">
				{#if c?.finding === 'new_revision' && !c.dismissed}
					<button
						type="button"
						class="btn btn-primary small"
						disabled={!!busy[i.document_id]}
						onclick={() => act(i.document_id, 'import')}
						data-testid="watch-import"
					>
						{busy[i.document_id] === 'import'
							? t.sourceWatch.importing
							: t.sourceWatch.importRevision}
					</button>
				{/if}
				{#if list?.enabled}
					<button
						type="button"
						class="btn small"
						disabled={!!busy[i.document_id]}
						onclick={() => act(i.document_id, 'check')}
						data-testid="watch-check"
					>
						{busy[i.document_id] === 'check' ? t.sourceWatch.checking : t.sourceWatch.checkNow}
					</button>
				{/if}
				{#if c?.finding && !c.dismissed}
					<button
						type="button"
						class="btn btn-ghost small"
						disabled={!!busy[i.document_id]}
						onclick={() => act(i.document_id, 'dismiss')}
					>
						{t.sourceWatch.dismiss}
					</button>
				{/if}
			</div>
		{/if}
		{#if notes[i.document_id]}
			{@const n = notes[i.document_id]}
			<p
				class={n.kind === 'error' ? 'bad small' : 'ok small'}
				role={n.kind === 'error' ? 'alert' : 'status'}
				data-testid="watch-note"
			>
				{n.text}
				{#if n.existing}
					<a href={resolve('/view/[doc]', { doc: String(n.existing) })}>
						{t.sourceWatch.openExisting}
					</a>
				{/if}
			</p>
		{/if}
	</li>
{/snippet}

<div class="container">
	<h1>{t.sourceWatch.title}</h1>
	<p class="muted">{t.sourceWatch.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !list}
		<StateMessage kind="loading" />
	{:else}
		{#if !list.enabled}
			<p class="notice" role="status" data-testid="watch-off">
				{t.sourceWatch.off}
				{#if session.isAdmin}<a href={resolve('/manage/settings')}>
						{t.sourceWatch.openSettings}
					</a>{/if}
			</p>
		{/if}

		{#if list.items.length === 0}
			<StateMessage kind="empty" title={t.sourceWatch.empty} />
		{:else}
			<section class="section" aria-labelledby="findings-h">
				<h2 id="findings-h">{t.sourceWatch.findings}</h2>
				{#if findings.length}
					<ul class="watch" data-testid="watch-findings">
						{#each findings as i (i.document_id)}{@render item(i)}{/each}
					</ul>
				{:else}
					<p class="muted" data-testid="watch-no-findings">{t.sourceWatch.noFindings}</p>
				{/if}
			</section>
			{#if others.length}
				<section class="section" aria-labelledby="others-h">
					<h2 id="others-h">{t.sourceWatch.others}</h2>
					<ul class="watch" data-testid="watch-others">
						{#each others as i (i.document_id)}{@render item(i)}{/each}
					</ul>
				</section>
			{/if}
		{/if}

		{#if session.isAdmin}
			<section class="card block" aria-labelledby="interval-h">
				<h2 id="interval-h">{t.sourceWatch.intervalTitle}</h2>
				<form class="interval" onsubmit={saveInterval}>
					<div class="field">
						<label for="watch-interval">{t.sourceWatch.intervalLabel}</label>
						<input
							id="watch-interval"
							type="number"
							min="1"
							max="365"
							required
							bind:value={interval}
							aria-describedby="watch-interval-help"
						/>
						<span class="help" id="watch-interval-help">{t.sourceWatch.intervalHelp}</span>
					</div>
					<div class="form-actions">
						<button type="submit" class="btn" disabled={intervalBusy}>
							{t.sourceWatch.saveInterval}
						</button>
						{#if intervalNote}
							<span
								class={intervalNote.kind === 'error' ? 'bad' : 'ok'}
								role={intervalNote.kind === 'error' ? 'alert' : 'status'}
							>
								{intervalNote.text}
							</span>
						{/if}
					</div>
				</form>
			</section>
		{/if}
	{/if}
</div>

<style>
	.watch {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.item {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.85rem 1rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
		min-width: 0;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.25rem 0.75rem;
	}

	.title {
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.finding {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border-radius: var(--mh-radius-sm);
		border-left: 4px solid var(--mh-honey-deep);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.finding.removed {
		border-left-color: var(--mh-danger);
		background: var(--mh-danger-soft);
	}

	.meta {
		margin: 0;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		color: var(--mh-muted);
	}

	.url {
		overflow-wrap: anywhere;
	}

	.small {
		font-size: 13.5px;
	}

	.block {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 1rem;
		margin: 1.5rem 0 1rem;
	}

	.block h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.interval input {
		max-width: 8rem;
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
