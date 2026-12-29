<script lang="ts">
	/**
	 * The Paperless-ngx tab of the Import page: search the archive,
	 * then link a document (the file stays in Paperless, its text is
	 * searchable here) or import a copy.
	 */
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, isAbort } from '#lib/api/index.ts';
	import type { PaperlessDocument } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { integrationError } from '#lib/integrations.ts';

	let query = $state('');
	let results = $state<PaperlessDocument[]>([]);
	let page = $state(1);
	let hasMore = $state(false);
	let searched = $state(false);
	let searching = $state(false);
	let error = $state('');
	/** `feature_disabled` / `not_configured`: shown as a notice, not an error. */
	let blocked = $state<'off' | 'unset' | null>(null);
	/** Paperless id → what is being done to it. */
	let busy = $state<Record<number, 'link' | 'import'>>({});
	let notice = $state<{ text: string; id: number } | null>(null);
	let controller: AbortController | null = null;

	const docType = (k: string) => (t.docTypes as Record<string, string>)[k] ?? k;

	async function run(more: boolean) {
		controller?.abort();
		const ctrl = new AbortController();
		controller = ctrl;
		searching = true;
		error = '';
		const next = more ? page + 1 : 1;
		try {
			const r = await api().paperlessSearch(query.trim(), next, ctrl.signal);
			results = more ? [...results, ...r.results] : r.results;
			page = r.page;
			hasMore = r.has_more;
			searched = true;
			blocked = null;
		} catch (e) {
			if (isAbort(e) || handleUnauthorized(e)) return;
			const r = integrationError(e);
			if (r.blocked) blocked = r.blocked;
			else error = r.message;
		} finally {
			if (controller === ctrl) searching = false;
		}
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void run(false);
	}

	async function act(d: PaperlessDocument, how: 'link' | 'import') {
		if (busy[d.id]) return;
		busy[d.id] = how;
		error = '';
		notice = null;
		try {
			const r =
				how === 'link' ? await api().paperlessLink(d.id) : await api().paperlessImport(d.id);
			const i = results.findIndex((x) => x.id === d.id);
			if (i >= 0) {
				results[i] = {
					...results[i],
					in_library: r.document.id,
					linked: r.document.kind === 'paperless'
				};
			}
			const title = r.document.title || d.title;
			notice = {
				text: fmt(how === 'link' ? t.integrations.linkedNotice : t.integrations.importedNotice, {
					title
				}),
				id: r.document.id
			};
		} catch (e) {
			if (handleUnauthorized(e)) return;
			const r = integrationError(e);
			if (r.blocked) blocked = r.blocked;
			else error = r.message;
		} finally {
			delete busy[d.id];
		}
	}

	onMount(() => {
		void run(false);
		return () => controller?.abort();
	});
</script>

<p class="muted">{t.integrations.paperlessIntro}</p>

{#if blocked}
	<p class="notice" role="status" data-testid="paperless-blocked">
		{blocked === 'off' ? t.integrations.off : t.integrations.notConfigured}
	</p>
{:else}
	<form class="search card" role="search" onsubmit={submit}>
		<label for="paperless-q">{t.integrations.search}</label>
		<div class="row">
			<input
				id="paperless-q"
				type="search"
				bind:value={query}
				autocomplete="off"
				data-testid="paperless-query"
			/>
			<button type="submit" class="btn btn-primary" disabled={searching}>
				{searching ? t.integrations.searching : t.integrations.searchSubmit}
			</button>
		</div>
	</form>

	{#if notice}
		<p class="notice" role="status" data-testid="paperless-notice">
			{notice.text}
			<a href={resolve('/view/[doc]', { doc: String(notice.id) })}>{t.integrations.open}</a>
		</p>
	{/if}
	{#if error}<p class="alert" role="alert">{error}</p>{/if}

	{#if !searched && searching}
		<StateMessage kind="loading" />
	{:else if searched && results.length === 0}
		<StateMessage kind="empty" message={t.integrations.noResults} />
	{:else}
		<ul class="results" data-testid="paperless-results">
			{#each results as d (d.id)}
				<li class="card result" data-testid="paperless-result">
					<div class="head">
						<strong class="title">{d.title}</strong>
						{#if d.created}<span class="muted">{d.created}</span>{/if}
					</div>
					<p class="meta muted">
						{#if d.document_type}<span>{d.document_type}</span>{/if}
						{#each d.tags as tag (tag)}<span class="badge">{tag}</span>{/each}
						<span>{fmt(t.integrations.mapsTo, { type: docType(d.doc_type) })}</span>
					</p>
					{#if d.snippet}<p class="snippet">{d.snippet}</p>{/if}
					<div class="acts">
						{#if d.in_library}
							<span class="badge ok">
								{d.linked ? t.integrations.linked : t.integrations.imported}
							</span>
							<a class="btn small" href={resolve('/view/[doc]', { doc: String(d.in_library) })}>
								{t.integrations.open}
							</a>
						{:else}
							<button
								type="button"
								class="btn btn-primary small"
								disabled={!!busy[d.id]}
								aria-label="{t.integrations.link}: {d.title}"
								onclick={() => act(d, 'link')}
								data-testid="paperless-link"
							>
								{busy[d.id] === 'link' ? t.integrations.linking : t.integrations.link}
							</button>
							<button
								type="button"
								class="btn small"
								disabled={!!busy[d.id]}
								aria-label="{t.integrations.import}: {d.title}"
								onclick={() => act(d, 'import')}
								data-testid="paperless-import"
							>
								{busy[d.id] === 'import' ? t.integrations.importing : t.integrations.import}
							</button>
						{/if}
					</div>
				</li>
			{/each}
		</ul>
		{#if hasMore}
			<button type="button" class="btn" disabled={searching} onclick={() => run(true)}>
				{t.integrations.more}
			</button>
		{/if}
	{/if}
{/if}

<style>
	.search {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		padding: 0.85rem;
		margin: 0.75rem 0;
	}

	.search label {
		font-weight: 600;
	}

	.row {
		display: flex;
		gap: 0.5rem;
	}

	.row input {
		flex: 1;
		min-width: 0;
	}

	.results {
		list-style: none;
		margin: 0.75rem 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.result {
		padding: 0.75rem 0.85rem;
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
	}

	.title {
		overflow-wrap: anywhere;
	}

	.meta {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.5rem;
		margin: 0;
		font-size: 0.9em;
	}

	.snippet {
		margin: 0;
		overflow-wrap: anywhere;
	}

	.acts {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
</style>
