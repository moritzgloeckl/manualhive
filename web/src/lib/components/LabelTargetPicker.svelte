<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { Device, Pin } from '#lib/api/types.ts';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	/**
	 * Picks what a sticker opens: a device, then its page or one of its quick
	 * pages. `deviceId` is '' until chosen; `target` is 'device' or 'pin:<id>'.
	 */
	let {
		id,
		devices,
		deviceId = $bindable(''),
		target = $bindable('device'),
		error = ''
	}: {
		id: string;
		devices: Device[];
		deviceId?: string;
		target?: string;
		error?: string;
	} = $props();

	let pins = $state<Pin[]>([]);
	let generation = 0;

	async function loadPins(dev: string) {
		const gen = ++generation;
		pins = [];
		if (!dev) return;
		try {
			const p = await api().devicePins(Number(dev));
			if (gen !== generation) return;
			pins = p;
			// A quick page of another device is no valid choice.
			if (target !== 'device' && !p.some((x) => `pin:${x.id}` === target)) target = 'device';
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	$effect(() => {
		void loadPins(deviceId);
	});

	const sorted = $derived([...devices].sort((a, b) => a.name.localeCompare(b.name)));
</script>

<div class="field">
	<label for="{id}-device">{t.picker.device}</label>
	<select
		id="{id}-device"
		bind:value={deviceId}
		aria-invalid={error ? true : undefined}
		aria-describedby={error ? `${id}-device-error` : undefined}
	>
		<option value="">{t.picker.chooseDevice}</option>
		{#each sorted as d (d.id)}
			<option value={String(d.id)}>{d.name}</option>
		{/each}
	</select>
	{#if error}<p class="field-error" id="{id}-device-error">{error}</p>{/if}
</div>
{#if deviceId}
	<div class="field">
		<label for="{id}-target">{t.picker.target}</label>
		<select id="{id}-target" bind:value={target}>
			<option value="device">{t.picker.devicePage}</option>
			{#each pins as p (p.id)}
				<option value="pin:{p.id}">
					{fmt(t.picker.pinPage, { title: p.title, page: p.page_no })}
				</option>
			{/each}
		</select>
	</div>
{/if}
