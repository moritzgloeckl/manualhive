<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { OutboundRequest } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { formatSize } from '#lib/upload.ts';

	const PAGE = 50;
	const FEATURES = Object.keys(t.settings.features);

	let items = $state<OutboundRequest[] | null>(null);
	let nextBefore = $state<number | null>(null);
	let feature = $state('');
	let error = $state('');
	let moreBusy = $state(false);

	async function load() {
		error = '';
		items = null;
		try {
			const page = await api().ledger({ limit: PAGE, feature: feature || undefined });
			items = page.items;
			nextBefore = page.next_before;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.ledger.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function more() {
		if (nextBefore === null || !items) return;
		moreBusy = true;
		try {
			const page = await api().ledger({
				limit: PAGE,
				before: nextBefore,
				feature: feature || undefined
			});
			items = [...items, ...page.items];
			nextBefore = page.next_before;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.ledger.error);
		} finally {
			moreBusy = false;
		}
	}

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
	const featureLabel = (k: string) => (t.settings.features as Record<string, string>)[k] ?? k;
</script>

<svelte:head>
	<title>{t.ledger.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.ledger.title}</h1>
	<p class="muted">{t.ledger.intro}</p>

	<div class="field filter">
		<label for="ledger-feature">{t.ledger.feature}</label>
		<select id="ledger-feature" bind:value={feature} onchange={load}>
			<option value="">{t.ledger.all}</option>
			{#each FEATURES as f (f)}
				<option value={f}>{featureLabel(f)}</option>
			{/each}
		</select>
	</div>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !items}
		<StateMessage kind="loading" />
	{:else if !items.length}
		<StateMessage kind="empty" message={t.ledger.empty} />
	{:else}
		<ul class="rows" data-testid="ledger">
			{#each items as r (r.id)}
				<li class="entry card">
					<div class="line">
						<strong>{r.method} {r.host}</strong>
						<span class="badge">{featureLabel(r.feature)}</span>
					</div>
					{#if r.url}<span class="url">{r.url}</span>{/if}
					<span class="row-sub">
						<time datetime={new Date(r.started_at).toISOString()}>{when(r.started_at)}</time>
						·
						{#if r.error}
							<span class="bad">{fmt(t.ledger.failed, { error: r.error })}</span>
						{:else}
							HTTP {r.status ?? '–'}
						{/if}
						{#if r.bytes !== null}· {formatSize(r.bytes)}{/if}
						{#if r.duration_ms !== null}· {fmt(t.ledger.duration, { ms: r.duration_ms })}{/if}
					</span>
				</li>
			{/each}
		</ul>
		{#if nextBefore !== null}
			<p>
				<button type="button" class="btn" onclick={more} disabled={moreBusy}>
					{moreBusy ? t.app.loading : t.app.loadMore}
				</button>
			</p>
		{/if}
	{/if}
</div>

<style>
	.filter {
		max-width: 20rem;
		margin-top: 1rem;
	}

	.entry {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.75rem 1rem;
	}

	.line {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}

	.url {
		font-family: ui-monospace, monospace;
		font-size: 0.9rem;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
	}
</style>
