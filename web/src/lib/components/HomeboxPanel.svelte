<script lang="ts">
	/**
	 * The Homebox tab of the Import page: pick inventory items, check
	 * the device drafts (a missing location is created), then create the
	 * devices with their attachments.
	 */
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, isAbort } from '#lib/api/index.ts';
	import type { HomeboxDraft, HomeboxImportResult, HomeboxItem } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { formatPrice, integrationError } from '#lib/integrations.ts';

	interface Row {
		draft: HomeboxDraft;
		include: boolean;
		name: string;
		brand: string;
		model: string;
		serial: string;
		purchaseDate: string;
		location: string;
		attachments: Record<string, boolean>;
	}

	let query = $state('');
	let items = $state<HomeboxItem[]>([]);
	let page = $state(1);
	let hasMore = $state(false);
	let loaded = $state(false);
	let loading = $state(false);
	let error = $state('');
	let blocked = $state<'off' | 'unset' | null>(null);
	let selected = $state<Record<string, boolean>>({});
	let rows = $state<Row[] | null>(null);
	let busy = $state(false);
	let result = $state<HomeboxImportResult | null>(null);
	let controller: AbortController | null = null;

	const chosen = $derived(Object.keys(selected).filter((k) => selected[k]));
	const docType = (k: string) => (t.docTypes as Record<string, string>)[k] ?? k;

	function fail(e: unknown) {
		const r = integrationError(e);
		if (r.blocked) blocked = r.blocked;
		else error = r.message;
	}

	async function list(more: boolean) {
		controller?.abort();
		const ctrl = new AbortController();
		controller = ctrl;
		loading = true;
		error = '';
		try {
			const r = await api().homeboxItems(query.trim(), more ? page + 1 : 1, ctrl.signal);
			items = more ? [...items, ...r.items] : r.items;
			page = r.page;
			hasMore = r.has_more;
			loaded = true;
			blocked = null;
		} catch (e) {
			if (isAbort(e) || handleUnauthorized(e)) return;
			fail(e);
		} finally {
			if (controller === ctrl) loading = false;
		}
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void list(false);
	}

	async function preview() {
		if (busy || chosen.length === 0) return;
		busy = true;
		error = '';
		result = null;
		try {
			const r = await api().homeboxPreview(chosen);
			rows = r.drafts.map((d) => ({
				draft: d,
				include: d.device_id === null,
				name: d.name,
				brand: d.brand ?? '',
				model: d.model ?? '',
				serial: d.serial ?? '',
				purchaseDate: d.purchase_date ?? '',
				location: d.location ?? '',
				attachments: Object.fromEntries(d.attachments.map((a) => [a.id, a.kind !== 'photo']))
			}));
		} catch (e) {
			if (handleUnauthorized(e)) return;
			fail(e);
		} finally {
			busy = false;
		}
	}

	const opt = (s: string) => (s.trim() ? s.trim() : null);

	async function create(event: SubmitEvent) {
		event.preventDefault();
		if (busy || !rows) return;
		const picked = rows.filter((r) => r.include && r.draft.device_id === null);
		if (picked.length === 0) return;
		busy = true;
		error = '';
		try {
			result = await api().homeboxImport(
				picked.map((r) => ({
					homebox_id: r.draft.homebox_id,
					name: r.name.trim() || r.draft.name,
					brand: opt(r.brand),
					model: opt(r.model),
					serial: opt(r.serial),
					purchase_date: opt(r.purchaseDate),
					price_cents: r.draft.price_cents,
					currency: r.draft.currency,
					seller: r.draft.seller,
					warranty_end: r.draft.warranty_end,
					warranty_notes: r.draft.warranty_notes,
					location: opt(r.location),
					attachments: Object.keys(r.attachments).filter((k) => r.attachments[k])
				}))
			);
			rows = null;
			selected = {};
			await list(false);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			fail(e);
		} finally {
			busy = false;
		}
	}

	onMount(() => {
		void list(false);
		return () => controller?.abort();
	});
</script>

<p class="muted">{t.integrations.homeboxIntro}</p>

{#if blocked}
	<p class="notice" role="status" data-testid="homebox-blocked">
		{blocked === 'off' ? t.integrations.off : t.integrations.notConfigured}
	</p>
{:else}
	{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{#if result}
		<div class="notice" role="status" data-testid="homebox-result">
			<p>{fmt(t.integrations.createdNotice, { count: result.created.length })}</p>
			{#if result.skipped.length}
				<p>{fmt(t.integrations.skippedNotice, { count: result.skipped.length })}</p>
			{/if}
			<ul>
				{#each result.created as c (c.device_id)}
					<li>
						<a href={resolve('/device/[id]', { id: String(c.device_id) })}>
							{t.integrations.openDevice} #{c.device_id}
						</a>
						{#each c.errors as err, i (i)}<span class="bad"> {err}</span>{/each}
					</li>
				{/each}
			</ul>
		</div>
	{/if}

	{#if rows}
		<form class="drafts" onsubmit={create} novalidate data-testid="homebox-preview">
			<h3>{t.integrations.previewTitle}</h3>
			{#each rows as row, i (row.draft.homebox_id)}
				<fieldset class="card draft">
					<legend>{row.draft.name}</legend>
					{#if row.draft.device_id !== null}
						<p class="muted">
							{t.integrations.alreadyDevice}
							<a href={resolve('/device/[id]', { id: String(row.draft.device_id) })}>
								{t.integrations.openDevice}
							</a>
						</p>
					{:else}
						<label class="check">
							<input type="checkbox" bind:checked={row.include} />
							{fmt(t.integrations.selectItem, { name: row.draft.name })}
						</label>
						<div class="grid">
							<label>
								<span>{t.devices.name}</span>
								<input id="hb-{i}-name" type="text" bind:value={row.name} autocomplete="off" />
							</label>
							<label>
								<span>{t.devices.brand}</span>
								<input type="text" bind:value={row.brand} autocomplete="off" />
							</label>
							<label>
								<span>{t.devices.model}</span>
								<input type="text" bind:value={row.model} autocomplete="off" />
							</label>
							<label>
								<span>{t.devices.serial}</span>
								<input type="text" bind:value={row.serial} autocomplete="off" />
							</label>
							<label>
								<span>{t.devices.purchaseDate}</span>
								<input type="date" bind:value={row.purchaseDate} />
							</label>
							<label>
								<span>{t.devices.location}</span>
								<input type="text" bind:value={row.location} autocomplete="off" />
							</label>
						</div>
						{#if row.draft.new_location && row.location.trim()}
							<p class="muted">{fmt(t.integrations.newLocation, { name: row.location.trim() })}</p>
						{/if}
						{#if row.draft.price_cents !== null}
							<p class="muted">
								{formatPrice(row.draft.price_cents, row.draft.currency)}
								{#if row.draft.seller}· {row.draft.seller}{/if}
							</p>
						{/if}
						{#if row.draft.attachments.length}
							<fieldset class="atts">
								<legend>{t.integrations.attachments}</legend>
								{#each row.draft.attachments as a (a.id)}
									<label class="check">
										<input type="checkbox" bind:checked={row.attachments[a.id]} />
										{a.title} <span class="muted">({docType(a.doc_type)})</span>
									</label>
								{/each}
							</fieldset>
						{/if}
					{/if}
				</fieldset>
			{/each}
			<div class="acts">
				<button type="submit" class="btn btn-primary" disabled={busy} data-testid="homebox-create">
					{busy ? t.integrations.creating : t.integrations.create}
				</button>
				<button type="button" class="btn" disabled={busy} onclick={() => (rows = null)}>
					{t.integrations.back}
				</button>
			</div>
		</form>
	{:else}
		<form class="search card" role="search" onsubmit={submit}>
			<label for="homebox-q">{t.integrations.searchItems}</label>
			<div class="row">
				<input id="homebox-q" type="search" bind:value={query} autocomplete="off" />
				<button type="submit" class="btn btn-primary" disabled={loading}>
					{loading ? t.integrations.searching : t.integrations.searchSubmit}
				</button>
			</div>
		</form>

		{#if !loaded && loading}
			<StateMessage kind="loading" />
		{:else if loaded && items.length === 0}
			<StateMessage kind="empty" message={t.integrations.noItems} />
		{:else}
			<ul class="items" data-testid="homebox-items">
				{#each items as it (it.id)}
					<li class="card item">
						{#if it.device_id !== null}
							<span><strong>{it.name}</strong></span>
							<a href={resolve('/device/[id]', { id: String(it.device_id) })}>
								{t.integrations.alreadyDevice}
							</a>
						{:else}
							<label class="check">
								<input type="checkbox" bind:checked={selected[it.id]} />
								<strong>{it.name}</strong>
							</label>
						{/if}
						{#if it.location}<span class="muted">{it.location}</span>{/if}
					</li>
				{/each}
			</ul>
			{#if hasMore}
				<button type="button" class="btn" disabled={loading} onclick={() => list(true)}>
					{t.integrations.more}
				</button>
			{/if}
			<div class="acts">
				<button
					type="button"
					class="btn btn-primary"
					disabled={busy || chosen.length === 0}
					onclick={preview}
					data-testid="homebox-preview-button"
				>
					{fmt(t.integrations.preview, { count: chosen.length })}
				</button>
			</div>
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

	.items {
		list-style: none;
		margin: 0.75rem 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.item {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
		padding: 0.6rem 0.85rem;
	}

	.drafts h3 {
		margin: 0.75rem 0 0.5rem;
	}

	.draft {
		margin: 0 0 0.75rem;
		padding: 0.75rem 0.85rem;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		min-width: 0;
	}

	.draft legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		gap: 0.5rem 0.75rem;
	}

	.grid label {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		font-size: 0.9em;
	}

	.atts {
		border: 0;
		margin: 0;
		padding: 0;
	}

	.acts {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin: 0.5rem 0;
	}

	.bad {
		color: var(--mh-danger);
	}

	.draft p {
		margin: 0;
	}
</style>
