<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { Brand, DeviceInput, Location } from '#lib/api/types.ts';
	import DeviceForm from '#lib/components/DeviceForm.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let locations = $state<Location[] | null>(null);
	let brands = $state<Brand[]>([]);
	let error = $state('');
	let saveError = $state('');
	let busy = $state(false);
	/** With more than one editable space, where the device goes. */
	const editable = $derived(session.editableSpaces);
	let spaceId = $state(
		String(session.space ?? session.spaces.find((s) => s.role === 'editor')?.id ?? '')
	);
	const spaceLocations = $derived(
		editable.length > 1 && locations
			? locations.filter((l) => String(l.space_id) === spaceId)
			: (locations ?? [])
	);

	async function load() {
		error = '';
		try {
			[locations, brands] = await Promise.all([api().locations(), api().brands()]);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		}
	}

	onMount(() => {
		void load();
	});

	async function create(input: DeviceInput) {
		busy = true;
		saveError = '';
		try {
			const d = await api().createDevice(
				editable.length > 1 && spaceId ? { ...input, space_id: Number(spaceId) } : input
			);
			await goto(resolve('/device/[id]', { id: String(d.id) }));
		} catch (e) {
			if (!handleUnauthorized(e)) saveError = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.devices.newTitle} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.devices.newTitle}</h1>
	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !locations}
		<StateMessage kind="loading" />
	{:else}
		{#if saveError}<p class="alert" role="alert">{saveError}</p>{/if}
		{#if editable.length > 1}
			<div class="field card space-pick">
				<label for="dev-space">{t.spaces.placeIn}</label>
				<select id="dev-space" bind:value={spaceId} aria-describedby="dev-space-help">
					{#each editable as s (s.id)}
						<option value={String(s.id)}>{s.name}</option>
					{/each}
				</select>
				<span class="help" id="dev-space-help">{t.spaces.placeInHelp}</span>
			</div>
		{/if}
		{#key spaceId}
			<DeviceForm
				locations={spaceLocations}
				{brands}
				{busy}
				submitLabel={t.devices.create}
				onsubmit={create}
				oncancel={() => history.back()}
			/>
		{/key}
		<p class="muted">{t.devices.photoAfterCreate}</p>
	{/if}
</div>

<style>
	.space-pick {
		margin-bottom: 1rem;
	}
</style>
