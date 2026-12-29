<script lang="ts">
	import { onDestroy, onMount, tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { SvelteSet } from 'svelte/reactivity';
	import { api } from '#lib/api/index.ts';
	import type { Brand, Device, Location, NameplateDraft, NameplateFiled } from '#lib/api/types.ts';
	import Icon from '#lib/components/Icon.svelte';
	import NameplateCard from '#lib/components/NameplateCard.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import {
		anyPending,
		batches,
		limitSelection,
		MAX_PHOTOS,
		mergeDrafts,
		POLL_MS
	} from '#lib/nameplates.ts';

	let drafts = $state<NameplateDraft[] | null>(null);
	let ocrAvailable = $state(true);
	let devices = $state<Device[]>([]);
	let locations = $state<Location[]>([]);
	let brands = $state<Brand[]>([]);
	let error = $state('');

	let takeInput = $state<HTMLInputElement>();
	let chooseInput = $state<HTMLInputElement>();
	let uploading = $state<{ done: number; total: number } | null>(null);
	let uploadNote = $state('');
	let uploadErrors = $state<string[]>([]);

	let notice = $state<{ text: string; device: Device | null } | null>(null);
	let noticeEl = $state<HTMLElement>();
	const editing = new SvelteSet<number>();
	let timer: ReturnType<typeof setTimeout> | null = null;
	let destroyed = false;

	async function load() {
		error = '';
		const a = api();
		try {
			const [list, devs, locs, brs] = await Promise.all([
				a.nameplates(),
				a.devices(),
				a.locations(),
				a.brands()
			]);
			drafts = list.drafts;
			ocrAvailable = list.ocr_available;
			devices = devs;
			locations = locs;
			brands = brs;
			schedule();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.nameplates.error);
		}
	}

	/** Refreshes the list while photos are being read. */
	function schedule() {
		if (timer) clearTimeout(timer);
		timer = null;
		if (destroyed || !drafts || !anyPending(drafts)) return;
		timer = setTimeout(() => void refresh(), POLL_MS);
	}

	async function refresh() {
		timer = null;
		try {
			const list = await api().nameplates();
			if (destroyed || !drafts) return;
			drafts = mergeDrafts(drafts, list.drafts, editing);
		} catch (e) {
			if (handleUnauthorized(e)) return;
		}
		schedule();
	}

	onMount(() => {
		void load();
	});

	onDestroy(() => {
		destroyed = true;
		if (timer) clearTimeout(timer);
	});

	function picked(input: HTMLInputElement) {
		const files = Array.from(input.files ?? []);
		input.value = '';
		void upload(files);
	}

	async function upload(files: File[]) {
		if (!files.length || uploading) return;
		const { take, dropped } = limitSelection(files, MAX_PHOTOS);
		uploadNote = dropped ? fmt(t.nameplates.tooMany, { max: MAX_PHOTOS }) : '';
		uploadErrors = [];
		notice = null;
		uploading = { done: 0, total: take.length };
		let added = 0;
		for (const group of batches(take)) {
			try {
				const res = await api().uploadNameplates(group);
				added += res.drafts.length;
				const known = new Set((drafts ?? []).map((d) => d.id));
				drafts = [...(drafts ?? []), ...res.drafts.filter((d) => !known.has(d.id))];
				uploadErrors = [
					...uploadErrors,
					...res.rejected.map((r) =>
						fmt(t.nameplates.rejected, { name: r.filename, message: r.message })
					)
				];
			} catch (e) {
				if (handleUnauthorized(e)) break;
				uploadErrors = [
					...uploadErrors,
					fmt(t.nameplates.uploadError, { message: errorMessage(e) })
				];
			}
			uploading = {
				done: Math.min(take.length, uploading.done + group.length),
				total: take.length
			};
		}
		uploading = null;
		if (added) {
			uploadNote = [plural(added, t.nameplates.uploadedOne, t.nameplates.uploaded), uploadNote]
				.filter(Boolean)
				.join(' ');
		}
		schedule();
	}

	async function announce(text: string, device: Device | null) {
		notice = { text, device };
		await tick();
		noticeEl?.focus();
	}

	function filed(d: NameplateDraft, r: NameplateFiled) {
		editing.delete(d.id);
		drafts = (drafts ?? []).filter((x) => x.id !== d.id);
		if (r.created) {
			devices = [...devices, r.device];
		} else {
			devices = devices.map((x) => (x.id === r.device.id ? r.device : x));
		}
		const key = r.created ? t.nameplates.created : t.nameplates.merged;
		void announce(fmt(key, { name: r.device.name }), r.device);
	}

	function discarded(d: NameplateDraft) {
		editing.delete(d.id);
		drafts = (drafts ?? []).filter((x) => x.id !== d.id);
		void announce(fmt(t.nameplates.discarded, { name: d.filename }), null);
	}

	function changed(d: NameplateDraft) {
		drafts = (drafts ?? []).map((x) => (x.id === d.id ? d : x));
		schedule();
	}

	function onediting(id: number, on: boolean) {
		if (on) editing.add(id);
		else editing.delete(id);
	}
</script>

<svelte:head>
	<title>{t.nameplates.title} · {t.app.name}</title>
</svelte:head>

<div class="container nameplates">
	<h1>{t.nameplates.title}</h1>
	<p class="muted">{t.nameplates.intro}</p>

	<section class="card capture" aria-label={t.nameplates.title}>
		<div class="capture-actions">
			<button
				type="button"
				class="btn btn-primary"
				onclick={() => takeInput?.click()}
				disabled={uploading !== null}
				data-testid="nameplate-take"
			>
				<Icon name="camera" size={18} />
				{t.nameplates.takePhoto}
			</button>
			<button
				type="button"
				class="btn"
				onclick={() => chooseInput?.click()}
				disabled={uploading !== null}
				data-testid="nameplate-choose"
			>
				<Icon name="upload" size={18} />
				{t.nameplates.choosePhotos}
			</button>
		</div>
		<input
			bind:this={takeInput}
			class="visually-hidden"
			type="file"
			accept="image/*"
			capture="environment"
			tabindex="-1"
			aria-label={t.nameplates.takePhoto}
			onchange={(e) => picked(e.currentTarget)}
		/>
		<input
			bind:this={chooseInput}
			class="visually-hidden"
			type="file"
			accept="image/jpeg,image/png,image/webp"
			multiple
			tabindex="-1"
			aria-label={t.nameplates.choosePhotos}
			data-testid="nameplate-file-input"
			onchange={(e) => picked(e.currentTarget)}
		/>
		<p class="help muted">{t.nameplates.pickHint}</p>
		{#if uploading}
			<p role="status" class="progress" data-testid="nameplate-uploading">
				{fmt(t.nameplates.uploading, { done: uploading.done, total: uploading.total })}
			</p>
			<div
				class="bar"
				role="progressbar"
				aria-label={t.nameplates.title}
				aria-valuemin="0"
				aria-valuemax={uploading.total}
				aria-valuenow={uploading.done}
			>
				<span style:width="{Math.round((uploading.done / Math.max(1, uploading.total)) * 100)}%"
				></span>
			</div>
		{:else if uploadNote}
			<p role="status" class="muted" data-testid="nameplate-uploaded">{uploadNote}</p>
		{/if}
		{#each uploadErrors as msg, i (i)}
			<p class="field-error" role="alert">{msg}</p>
		{/each}
	</section>

	<div tabindex="-1" bind:this={noticeEl} class="notice-slot">
		{#if notice}
			<p class="notice" role="status" data-testid="nameplate-notice">
				{notice.text}
				{#if notice.device}
					<a href={resolve('/device/[id]', { id: String(notice.device.id) })}>
						{t.nameplates.openDevice}
					</a>
				{/if}
			</p>
		{/if}
	</div>

	<section class="section" aria-labelledby="review-h">
		<div class="page-head">
			<h2 id="review-h">{t.nameplates.review}</h2>
			{#if drafts?.length}
				<span class="badge" data-testid="nameplate-count">
					{plural(drafts.length, t.nameplates.countOne, t.nameplates.count)}
				</span>
			{/if}
		</div>
		{#if !ocrAvailable}
			<p class="alert">{t.nameplates.noOcr}</p>
		{/if}
		{#if error}
			<StateMessage kind="error" message={error} onretry={load} />
		{:else if !drafts}
			<StateMessage kind="loading" />
		{:else if !drafts.length}
			<StateMessage kind="empty" title={t.nameplates.empty} message={t.nameplates.emptyHelp} />
		{:else}
			<ul class="drafts" data-testid="nameplate-drafts">
				{#each drafts as d (d.id)}
					<li>
						<NameplateCard
							draft={d}
							{devices}
							{locations}
							{brands}
							onfiled={filed}
							ondiscarded={discarded}
							onchanged={changed}
							{onediting}
						/>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<style>
	.capture {
		display: grid;
		gap: 8px;
	}

	.capture > * {
		margin: 0;
	}

	.capture-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.capture-actions .btn {
		display: inline-flex;
		align-items: center;
		gap: 8px;
	}

	@media (max-width: 899px) {
		.capture-actions .btn {
			flex: 1 1 140px;
			justify-content: center;
			min-height: var(--mh-tap);
		}
	}

	.help {
		font-size: 13px;
	}

	.bar {
		height: 6px;
		border-radius: 3px;
		background: var(--mh-line-2);
		overflow: hidden;
	}

	.bar span {
		display: block;
		height: 100%;
		background: var(--mh-honey-deep);
	}

	.notice-slot:focus {
		outline: none;
	}

	.notice-slot:focus-visible {
		outline: 2px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	.drafts {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 12px;
	}
</style>
