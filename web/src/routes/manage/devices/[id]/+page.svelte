<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Brand, DeviceDetail, DeviceInput, Document, Location } from '#lib/api/types.ts';
	import { devicePhoto } from '#lib/badge.ts';
	import DeviceForm from '#lib/components/DeviceForm.svelte';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let device = $state<DeviceDetail | null>(null);
	let locations = $state<Location[]>([]);
	let brands = $state<Brand[]>([]);
	let error = $state('');
	let notFound = $state(false);
	let saveError = $state('');
	let saved = $state(false);
	let busy = $state(false);
	/** Bumped after a save so the form restarts from the stored values. */
	let formKey = $state(0);

	const id = $derived(Number(page.params.id));
	let generation = 0;

	async function load(deviceId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		device = null;
		try {
			const a = api();
			const [d, locs, brs] = await Promise.all([a.device(deviceId), a.locations(), a.brands()]);
			if (gen !== generation) return;
			device = d;
			locations = locs;
			brands = brs;
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.devices.error);
		}
	}

	$effect(() => {
		void load(id);
	});

	async function save(input: DeviceInput) {
		if (!device) return;
		busy = true;
		saveError = '';
		saved = false;
		try {
			device = await api().updateDevice(device.id, input);
			saved = true;
			formKey++;
		} catch (e) {
			if (!handleUnauthorized(e)) saveError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!device) return;
		const ok = await confirmDestructive(
			fmt(t.devices.deleteConfirm, { name: device.name }),
			t.devices.delete
		);
		if (!ok) return;
		busy = true;
		saveError = '';
		try {
			await api().deleteDevice(device.id);
			await goto(resolve('/manage/devices'));
		} catch (e) {
			if (!handleUnauthorized(e)) saveError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	let photoBusy = $state(false);
	let photoNote = $state('');
	let photoError = $state('');

	async function uploadPhoto(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!device || !file) return;
		photoBusy = true;
		photoNote = '';
		photoError = '';
		try {
			const d = await api().setDevicePhoto(device.id, file);
			device = { ...device, photo_sha256: d.photo_sha256, photo_mime: d.photo_mime };
			photoNote = t.devices.photoSaved;
		} catch (err) {
			if (!handleUnauthorized(err)) photoError = errorMessage(err);
		} finally {
			photoBusy = false;
		}
	}

	async function removePhoto() {
		if (!device) return;
		photoBusy = true;
		photoNote = '';
		photoError = '';
		try {
			await api().removeDevicePhoto(device.id);
			device = { ...device, photo_sha256: null, photo_mime: null };
			photoNote = t.devices.photoRemoved;
		} catch (err) {
			if (!handleUnauthorized(err)) photoError = errorMessage(err);
		} finally {
			photoBusy = false;
		}
	}

	/** Other spaces this editor can move the device to. */
	const targets = $derived(
		device && session.editableSpaces.some((s) => s.id === device!.space_id)
			? session.editableSpaces.filter((s) => s.id !== device!.space_id)
			: []
	);
	let moveTo = $state('');
	let moveLocation = $state('');
	let moveNote = $state('');
	const moveLocations = $derived(
		locations.filter((l) => moveTo !== '' && String(l.space_id) === moveTo)
	);

	async function moveSpace(e: SubmitEvent) {
		e.preventDefault();
		if (!device || !moveTo) return;
		const target = targets.find((s) => String(s.id) === moveTo);
		busy = true;
		saveError = '';
		moveNote = '';
		try {
			await api().moveDevice(device.id, Number(moveTo), moveLocation ? Number(moveLocation) : null);
			device = await api().device(device.id);
			formKey++;
			moveTo = '';
			moveLocation = '';
			moveNote = fmt(t.spaces.moved, { name: target?.name ?? '' });
		} catch (err) {
			if (!handleUnauthorized(err)) saveError = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function unlink(doc: Document) {
		if (!device) return;
		const name = titleOf(doc, device.name);
		const ok = await confirmDestructive(fmt(t.devices.unlinkConfirm, { name }), t.devices.remove);
		if (!ok) return;
		busy = true;
		saveError = '';
		try {
			await api().unlinkDocument(device.id, doc.id);
			device = await api().device(device.id);
		} catch (e) {
			if (!handleUnauthorized(e)) saveError = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title
		>{device ? fmt(t.devices.editTitle, { name: device.name }) : t.app.loading} · {t.app
			.name}</title
	>
</svelte:head>

<div class="container">
	{#if notFound}
		<h1>{t.devices.title}</h1>
		<StateMessage kind="empty" title={t.devices.notFound} />
		<a class="btn" href={resolve('/manage/devices')}>{t.devices.title}</a>
	{:else if error}
		<h1>{t.devices.title}</h1>
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !device}
		<StateMessage kind="loading" />
	{:else}
		<div class="page-head">
			<h1>{fmt(t.devices.editTitle, { name: device.name })}</h1>
			<a class="btn small" href={resolve('/device/[id]', { id: String(device.id) })}>
				{t.devices.view}
			</a>
		</div>
		{#if saveError}<p class="alert" role="alert">{saveError}</p>{/if}
		{#if saved}<p class="notice" role="status">{t.app.saved}</p>{/if}
		{#key formKey}
			<DeviceForm
				{device}
				locations={locations.filter((l) => l.space_id === device!.space_id)}
				{brands}
				{busy}
				submitLabel={t.devices.save}
				onsubmit={save}
			/>
		{/key}

		<section class="section" aria-labelledby="photo-h" data-testid="device-photo">
			<h2 id="photo-h">{t.devices.photo}</h2>
			<p class="muted">{t.devices.photoHelp}</p>
			<div class="photo-row">
				<HexBadge
					name={device.name}
					emoji={device.icon_emoji}
					photo={devicePhoto(device)}
					size={72}
				/>
				<div class="photo-actions">
					<label class="btn small" class:disabled={photoBusy}>
						{photoBusy
							? t.devices.photoUploading
							: device.photo_sha256
								? t.devices.photoReplace
								: t.devices.photoChoose}
						<input
							class="visually-hidden"
							type="file"
							accept="image/*"
							disabled={photoBusy}
							onchange={uploadPhoto}
							data-testid="photo-input"
						/>
					</label>
					{#if device.photo_sha256}
						<button
							type="button"
							class="btn small danger"
							disabled={photoBusy}
							onclick={removePhoto}
							data-testid="photo-remove"
						>
							{t.devices.photoRemove}
						</button>
					{/if}
				</div>
			</div>
			{#if photoError}<p class="alert" role="alert">{photoError}</p>{/if}
			{#if photoNote}<p class="notice" role="status">{photoNote}</p>{/if}
		</section>

		<section class="section" aria-labelledby="docs-h">
			<h2 id="docs-h">{t.devices.documents}</h2>
			{#if device.documents.length}
				<ul class="rows">
					{#each device.documents as doc (doc.id)}
						{@const name = titleOf(doc, device.name)}
						<li class="doc">
							<a href={resolve('/view/[doc]', { doc: String(doc.id) })}>{name}</a>
							<button
								type="button"
								class="btn small danger"
								disabled={busy}
								aria-label={fmt(t.devices.unlink, { name })}
								onclick={() => unlink(doc)}
							>
								{t.devices.remove}
							</button>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted">{t.devices.noDocuments}</p>
			{/if}
		</section>

		{#if targets.length}
			<section class="section" aria-labelledby="move-h" data-testid="device-move">
				<h2 id="move-h">{t.spaces.moveTitle}</h2>
				<p class="muted">{t.spaces.moveHelp}</p>
				<form class="card" onsubmit={moveSpace}>
					<div class="field">
						<label for="move-space">{t.spaces.moveTarget}</label>
						<select id="move-space" bind:value={moveTo} onchange={() => (moveLocation = '')}>
							<option value="">{t.app.none}</option>
							{#each targets as s (s.id)}
								<option value={String(s.id)}>{s.name}</option>
							{/each}
						</select>
					</div>
					{#if moveLocations.length}
						<div class="field">
							<label for="move-location">{t.spaces.moveLocation}</label>
							<select id="move-location" bind:value={moveLocation}>
								<option value="">{t.spaces.noLocation}</option>
								{#each moveLocations as l (l.id)}
									<option value={String(l.id)}>{l.name}</option>
								{/each}
							</select>
						</div>
					{/if}
					<button type="submit" class="btn" disabled={busy || !moveTo}>
						{t.spaces.moveButton}
					</button>
				</form>
				{#if moveNote}<p class="notice" role="status">{moveNote}</p>{/if}
			</section>
		{/if}

		<section class="section danger-zone">
			<button type="button" class="btn danger" disabled={busy} onclick={remove}>
				{t.devices.delete}
			</button>
		</section>
	{/if}
</div>

<style>
	.doc {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		padding: 0.5rem 0.5rem 0.5rem 1rem;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
	}

	.doc a {
		font-weight: 700;
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
	}

	.photo-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 1rem;
	}

	.photo-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.photo-actions label {
		position: relative;
	}

	.photo-actions label:focus-within {
		outline: 2px solid var(--mh-primary-line);
		outline-offset: 2px;
	}

	.danger-zone {
		border-top: 1px solid var(--mh-line);
		padding-top: 1.25rem;
	}
</style>
