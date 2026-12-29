<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { Document, Essential, Location } from '#lib/api/types.ts';
	import ShareLinks from '#lib/components/ShareLinks.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { locationOptions } from '#lib/manage.ts';
	import { session } from '#lib/session.svelte.ts';

	/** The spaces whose house manual can be shared here. */
	const shareSpaces = $derived(
		session.space !== null
			? session.spaces.filter((sp) => sp.id === session.space && sp.role === 'editor')
			: session.editableSpaces
	);

	let essentials = $state<Essential[] | null>(null);
	let locations = $state<Location[]>([]);
	let documents = $state<Document[]>([]);
	let error = $state('');
	let actionError = $state('');
	let notice = $state('');
	let busy = $state(false);

	/** null: adding a new card. */
	let editing = $state<Essential | null>(null);
	let title = $state('');
	let body = $state('');
	let locationId = $state('');
	let documentId = $state('');
	let pageNo = $state('');
	let submitted = $state(false);

	const errors = $derived({
		title: title.trim() ? '' : t.essentials.titleRequired,
		page: !pageNo.trim()
			? ''
			: !/^\d+$/.test(pageNo.trim()) || Number(pageNo) < 1
				? t.essentials.pageInvalid
				: !documentId
					? t.essentials.pageNeedsDocument
					: ''
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');

	async function load() {
		error = '';
		try {
			const a = api();
			[essentials, locations, documents] = await Promise.all([
				a.essentials(),
				a.locations(),
				a.documents()
			]);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.essentials.error);
		}
	}

	onMount(() => {
		void load();
	});

	function reset() {
		editing = null;
		title = '';
		body = '';
		locationId = '';
		documentId = '';
		pageNo = '';
		submitted = false;
	}

	async function startEdit(e: Essential) {
		editing = e;
		title = e.title;
		body = e.body;
		locationId = e.location_id === null ? '' : String(e.location_id);
		documentId = e.document_id === null ? '' : String(e.document_id);
		pageNo = e.page_no === null ? '' : String(e.page_no);
		submitted = false;
		notice = '';
		await tick();
		document.getElementById('ess-title')?.focus();
	}

	async function save(ev: SubmitEvent) {
		ev.preventDefault();
		submitted = true;
		if (errors.title || errors.page) {
			document.getElementById(errors.title ? 'ess-title' : 'ess-page')?.focus();
			return;
		}
		busy = true;
		actionError = '';
		notice = '';
		const input = {
			title: title.trim(),
			body: body.trim(),
			location_id: locationId ? Number(locationId) : null,
			document_id: documentId ? Number(documentId) : null,
			page_no: documentId && pageNo.trim() ? Number(pageNo) : null,
			sort: editing?.sort ?? 0
		};
		try {
			if (editing) await api().updateEssential(editing.id, input);
			else await api().createEssential(input);
			notice = t.app.saved;
			reset();
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function remove(e: Essential) {
		const ok = await confirmDestructive(
			fmt(t.essentials.deleteConfirm, { name: e.title }),
			t.app.delete
		);
		if (!ok) return;
		busy = true;
		actionError = '';
		try {
			await api().deleteEssential(e.id);
			if (editing?.id === e.id) reset();
			await load();
		} catch (err) {
			if (!handleUnauthorized(err)) actionError = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	const docName = (id: number | null) => {
		const d = documents.find((x) => x.id === id);
		return d ? titleOf(d) : '';
	};
</script>

<svelte:head>
	<title>{t.essentials.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.essentials.title}</h1>
	<p class="muted">{t.essentials.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !essentials}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if notice}<p class="notice" role="status">{notice}</p>{/if}
		{#if !essentials.length}
			<StateMessage kind="empty" message={t.essentials.empty} />
		{:else}
			<ul class="rows">
				{#each essentials as e (e.id)}
					<li class="ess card">
						<div>
							<span class="row-title">{e.title}</span>
							{#if e.body}<span class="row-sub body">{e.body}</span>{/if}
							{#if e.document_id !== null}
								<span class="row-sub">
									{docName(e.document_id)}{#if e.page_no}
										· {fmt(t.device.pinPage, { page: e.page_no })}{/if}
								</span>
							{/if}
						</div>
						<div class="tools">
							<button
								type="button"
								class="btn small"
								disabled={busy}
								aria-label={fmt(t.essentials.editLabel, { name: e.title })}
								onclick={() => startEdit(e)}
							>
								{t.app.edit}
							</button>
							<button
								type="button"
								class="btn small danger"
								disabled={busy}
								aria-label={fmt(t.essentials.deleteLabel, { name: e.title })}
								onclick={() => remove(e)}
							>
								{t.app.delete}
							</button>
						</div>
					</li>
				{/each}
			</ul>
		{/if}

		<section class="section" aria-labelledby="ess-form-h">
			<h2 id="ess-form-h">
				{editing ? fmt(t.essentials.editTitle, { name: editing.title }) : t.essentials.addTitle}
			</h2>
			<form class="card" onsubmit={save} novalidate>
				<TextField
					id="ess-title"
					label={t.essentials.titleLabel}
					bind:value={title}
					error={shown('title')}
					autocomplete="off"
				/>
				<TextField
					id="ess-body"
					label={t.essentials.body}
					help={t.essentials.bodyHelp}
					bind:value={body}
					multiline
				/>
				<div class="grid">
					<div class="field">
						<label for="ess-location">{t.essentials.location}</label>
						<select id="ess-location" bind:value={locationId}>
							<option value="">{t.app.none}</option>
							{#each locationOptions(locations) as o (o.id)}
								<option value={String(o.id)}>{o.label}</option>
							{/each}
						</select>
					</div>
					<div class="field">
						<label for="ess-doc">{t.essentials.document}</label>
						<select id="ess-doc" bind:value={documentId}>
							<option value="">{t.app.none}</option>
							{#each documents as d (d.id)}
								<option value={String(d.id)}>{titleOf(d)}</option>
							{/each}
						</select>
					</div>
					<TextField
						id="ess-page"
						label={t.essentials.page}
						bind:value={pageNo}
						error={shown('page')}
						inputmode="numeric"
						autocomplete="off"
					/>
				</div>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary" disabled={busy}>
						{editing ? t.app.save : t.essentials.add}
					</button>
					{#if editing}
						<button type="button" class="btn" onclick={reset}>{t.app.cancel}</button>
					{/if}
				</div>
			</form>
		</section>
		{#if !session.lan}
			{#each shareSpaces as sp (sp.id)}
				<ShareLinks
					target={{ space: sp.id }}
					intro={session.multiSpace
						? `${t.shareLinks.introSpace} (${sp.name})`
						: t.shareLinks.introSpace}
				/>
			{/each}
		{/if}
	{/if}
</div>

<style>
	.ess {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		padding: 0.85rem 1rem;
	}

	.body {
		white-space: pre-line;
	}

	.tools {
		display: flex;
		gap: 0.4rem;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		column-gap: 1rem;
	}
</style>
