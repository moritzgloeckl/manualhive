<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Device, DocumentDetail } from '#lib/api/types.ts';
	import Icon from '#lib/components/Icon.svelte';
	import LinkForm from '#lib/components/LinkForm.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, plural, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { docTitle } from '#lib/titles.ts';
	import { formatSize } from '#lib/upload.ts';

	/**
	 * A link document: a web manual or a video, its timestamps as
	 * deep links, notes, the saved copy (served sandboxed from /api) and the
	 * devices it belongs to.
	 */
	const id = $derived(Number(page.params.doc));

	let doc = $state<DocumentDetail | null>(null);
	let devices = $state<Device[]>([]);
	let notFound = $state(false);
	let error = $state('');
	let notice = $state('');
	let actionError = $state('');
	let busy = $state(false);
	let editing = $state(false);
	let addDevice = $state<number | ''>('');
	let generation = 0;

	async function load(docId: number) {
		const gen = ++generation;
		notFound = false;
		error = '';
		doc = null;
		try {
			const d = await api().document(docId);
			if (gen !== generation) return;
			if (d.kind !== 'link') {
				// A stored file: the viewer shows it.
				void goto(resolve('/view/[doc]', { doc: String(docId) }), { replaceState: true });
				return;
			}
			doc = d;
			api()
				.recordRecent({ document_id: docId })
				.catch(() => {});
			if (session.canEdit) devices = await api().devices();
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.links.loadError);
		}
	}

	$effect(() => {
		void load(id);
	});

	const title = $derived(doc ? docTitle(doc) : '');
	const link = $derived(doc?.link ?? null);
	const isVideo = $derived(doc?.doc_type === 'video');
	const host = $derived.by(() => {
		try {
			return link ? new URL(link.url).hostname : '';
		} catch {
			return '';
		}
	});
	const unlinked = $derived(
		doc ? devices.filter((d) => !doc!.devices.some((x) => x.id === d.id)) : []
	);

	async function act(run: () => Promise<void>) {
		busy = true;
		actionError = '';
		notice = '';
		try {
			await run();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	const reload = async () => {
		doc = await api().document(id);
	};

	function takeCopy() {
		void act(async () => {
			notice = t.links.copyBusy;
			await api().takeSnapshot(id);
			await reload();
			notice = t.links.copyDone;
		});
	}

	async function removeCopy() {
		if (!(await confirmDestructive(t.links.copyRemoveConfirm, t.links.copyRemove))) return;
		void act(async () => {
			await api().deleteSnapshot(id);
			await reload();
			notice = t.links.copyRemoved;
		});
	}

	function link_device() {
		if (addDevice === '') return;
		const deviceId = addDevice;
		void act(async () => {
			await api().linkDocument(deviceId, id);
			addDevice = '';
			await reload();
		});
	}

	function unlink(device: { id: number }) {
		void act(async () => {
			await api().unlinkDocument(device.id, id);
			await reload();
		});
	}

	async function remove() {
		if (!doc) return;
		const ok = await confirmDestructive(
			fmt(t.links.deleteConfirm, { name: title }),
			t.links.delete
		);
		if (!ok) return;
		void act(async () => {
			await api().deleteDocument(id);
			const first = doc?.devices[0];
			void goto(first ? resolve('/device/[id]', { id: String(first.id) }) : resolve('/browse'), {
				replaceState: true
			});
		});
	}

	const dateOf = (ms: number) =>
		new Date(ms).toLocaleDateString(locale, { year: 'numeric', month: 'short', day: 'numeric' });
</script>

<svelte:head>
	<title>{title || t.links.pageTitle} · {t.app.name}</title>
</svelte:head>

<div class="container narrow" data-testid="link-page">
	{#if notFound}
		<StateMessage kind="error" message={t.links.notFound} />
	{:else if error}
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !doc || !link}
		<StateMessage kind="loading" />
	{:else}
		<p class="eyebrow">
			<span class="badge">{isVideo ? t.links.videoBadge : t.links.linkBadge}</span>
			{host}
		</p>
		<h1>{title}</h1>

		{#if notice}<p class="notice" role="status">{notice}</p>{/if}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}

		{#if editing}
			<section class="card" aria-labelledby="edit-h">
				<h2 id="edit-h">{t.links.editTitle}</h2>
				<LinkForm
					{doc}
					idPrefix="edit-link"
					onsaved={async () => {
						editing = false;
						await reload();
					}}
					oncancel={() => (editing = false)}
				/>
			</section>
		{:else}
			<div class="actions">
				<!-- On the home network an address with a price in it arrives
				     as "[redacted]": there is nothing to open then. -->
				{#if link.url !== '[redacted]'}
					<a
						class="btn btn-primary"
						href={link.url}
						target="_blank"
						rel="noopener noreferrer external"
						data-testid="link-open"
					>
						<Icon name={isVideo ? 'play' : 'external'} size={18} />
						{isVideo ? t.links.watch : t.links.open}
						<span class="visually-hidden">{t.links.opensElsewhere}</span>
					</a>
				{/if}
				{#if session.canEdit}
					<button type="button" class="btn" onclick={() => (editing = true)}>
						{t.links.edit}
					</button>
				{/if}
			</div>
			<p class="url muted">{link.url}</p>

			{#if link.timestamps.length}
				<section aria-labelledby="ts-h">
					<h2 id="ts-h">{t.links.jumpTo}</h2>
					<ul class="stamps" data-testid="link-timestamps">
						{#each link.timestamps as ts, i (i)}
							<li>
								<a href={ts.url} target="_blank" rel="noopener noreferrer external">
									<span class="time">{ts.time}</span>
									<span>{ts.label || ts.time}</span>
									<span class="visually-hidden">
										{fmt(t.links.jumpHidden, { label: ts.label, time: ts.time })}
										{t.links.opensElsewhere}
									</span>
								</a>
							</li>
						{/each}
					</ul>
				</section>
			{/if}

			{#if link.notes.trim()}
				<section aria-labelledby="notes-h">
					<h2 id="notes-h">{t.links.notes}</h2>
					<p class="notes">{link.notes}</p>
				</section>
			{/if}
		{/if}

		{#if !isVideo || link.snapshot}
			<section aria-labelledby="copy-h">
				<h2 id="copy-h">{t.links.copy}</h2>
				{#if link.snapshot}
					<p class="muted">
						{fmt(t.links.copyTaken, {
							date: dateOf(link.snapshot.taken_at),
							size: formatSize(link.snapshot.size)
						})}
					</p>
					<div class="actions">
						<a
							class="btn"
							href={api().snapshotUrl(id)}
							target="_blank"
							rel="noopener noreferrer"
							data-testid="snapshot-link"
						>
							{t.links.copyView}<span class="visually-hidden">{t.links.opensElsewhere}</span>
						</a>
						{#if session.canEdit}
							<button type="button" class="btn" disabled={busy} onclick={takeCopy}>
								{t.links.copyRefresh}
							</button>
							<button type="button" class="btn btn-ghost" disabled={busy} onclick={removeCopy}>
								{t.links.copyRemove}
							</button>
						{/if}
					</div>
				{:else}
					<p class="muted">{t.links.copyNone}</p>
					{#if session.canEdit}
						<button type="button" class="btn" disabled={busy} onclick={takeCopy}>
							{busy ? t.links.copyBusy : t.links.copyTake}
						</button>
					{/if}
				{/if}
			</section>
		{/if}

		<section aria-labelledby="dev-h">
			<h2 id="dev-h">{t.links.devices}</h2>
			{#if doc.devices.length}
				<ul class="devs">
					{#each doc.devices as d (d.id)}
						<li>
							<a href={resolve('/device/[id]', { id: String(d.id) })}>{d.name}</a>
							{#if session.canEdit}
								<button
									type="button"
									class="btn btn-ghost small"
									disabled={busy}
									onclick={() => unlink(d)}
								>
									×<span class="visually-hidden">{d.name}</span>
								</button>
							{/if}
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted">{t.links.noDevices}</p>
			{/if}
			{#if session.canEdit && unlinked.length}
				<div class="add-dev">
					<label class="visually-hidden" for="link-device">{t.inbox.assignLabel}</label>
					<select id="link-device" bind:value={addDevice}>
						<option value="">{t.inbox.assignChoose}</option>
						{#each unlinked as d (d.id)}
							<option value={d.id}>{d.name}</option>
						{/each}
					</select>
					<button
						type="button"
						class="btn small"
						disabled={busy || addDevice === ''}
						onclick={link_device}
					>
						{t.inbox.assignSubmit}
					</button>
				</div>
			{/if}
		</section>

		{#if session.canEdit}
			<section class="danger">
				<button type="button" class="btn btn-ghost" disabled={busy} onclick={remove}>
					{t.links.delete}
				</button>
			</section>
		{/if}
		<p class="muted small-print">
			{plural(link.timestamps.length, t.links.timestampsOne, t.links.timestampsCount)}
		</p>
	{/if}
</div>

<style>
	.narrow {
		max-width: 46rem;
	}

	.eyebrow {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin: 1rem 0 0.25rem;
		color: var(--mh-muted);
	}

	.badge {
		padding: 0.1rem 0.5rem;
		border-radius: 999px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font-size: 0.8rem;
		font-weight: 700;
	}

	h1 {
		margin-top: 0;
		overflow-wrap: anywhere;
	}

	section {
		margin-top: 1.5rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.url {
		margin: 0.5rem 0 0;
		font-size: 0.85rem;
		overflow-wrap: anywhere;
	}

	.stamps,
	.devs {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.stamps li + li,
	.devs li + li {
		border-top: 1px solid var(--mh-line);
	}

	.stamps a {
		display: flex;
		gap: 0.75rem;
		align-items: baseline;
		min-height: 44px;
		padding: 0.6rem 0.25rem;
		color: var(--mh-text);
		text-decoration: none;
	}

	.stamps a:hover span:nth-child(2) {
		text-decoration: underline;
	}

	.time {
		min-width: 4.5rem;
		font-variant-numeric: tabular-nums;
		font-weight: 700;
	}

	.notes {
		white-space: pre-wrap;
	}

	.devs li {
		display: flex;
		align-items: center;
		justify-content: space-between;
		min-height: 44px;
	}

	.add-dev {
		display: flex;
		gap: 0.5rem;
		margin-top: 0.75rem;
	}

	.danger {
		margin-top: 2rem;
	}

	.small-print {
		font-size: 0.8rem;
	}
</style>
