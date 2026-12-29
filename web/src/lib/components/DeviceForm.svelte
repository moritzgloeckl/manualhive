<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { Brand, DeviceDetail, DeviceInput, Location, Preset } from '#lib/api/types.ts';
	import { findPreset } from '#lib/presets.ts';
	import { ICON_EMOJIS, isIconEmoji } from '#lib/badge.ts';
	import TextField from '#lib/components/TextField.svelte';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { locationOptions } from '#lib/manage.ts';
	import { isDateOrEmpty, orNull } from '#lib/validate.ts';

	let {
		device = null,
		locations,
		brands,
		busy = false,
		submitLabel,
		onsubmit,
		oncancel
	}: {
		device?: DeviceDetail | null;
		locations: Location[];
		brands: Brand[];
		busy?: boolean;
		submitLabel: string;
		onsubmit: (input: DeviceInput) => void;
		oncancel?: () => void;
	} = $props();

	// The form edits a copy; `device` only provides the starting values.
	const start = untrack(() => device);
	let name = $state(start?.name ?? '');
	let brand = $state(start?.brand ?? '');
	let model = $state(start?.model ?? '');
	let deviceType = $state(start?.device_type ?? '');
	let category = $state(start?.category ?? '');
	let locationId = $state(start?.location_id != null ? String(start.location_id) : '');
	let serial = $state(start?.serial ?? '');
	let purchaseDate = $state(start?.purchase_date ?? '');
	let warrantyEnd = $state(start?.warranty_end ?? '');
	let warrantyStart = $state(start?.warranty_start ?? '');
	let warrantyNotes = $state(start?.warranty_notes ?? '');
	let seller = $state(start?.seller ?? '');
	let iconEmoji = $state(start?.icon_emoji ?? '');
	let submitted = $state(false);
	let presets = $state<Preset[]>([]);

	onMount(() => {
		api()
			.presets()
			.then((p) => (presets = p))
			.catch(() => {});
	});

	/** A category with a preset suggests its icon when none is chosen. */
	function categoryInput() {
		const p = findPreset(presets, category);
		if (p && !iconEmoji.trim() && !start?.photo_sha256 && isIconEmoji(p.icon)) iconEmoji = p.icon;
	}

	const errors = $derived({
		name: name.trim() ? '' : t.devices.nameRequired,
		purchaseDate: isDateOrEmpty(purchaseDate) ? '' : t.devices.dateInvalid,
		warrantyEnd: isDateOrEmpty(warrantyEnd) ? '' : t.devices.dateInvalid,
		warrantyStart: !isDateOrEmpty(warrantyStart)
			? t.devices.dateInvalid
			: warrantyStart.trim() && warrantyEnd.trim() && warrantyStart.trim() > warrantyEnd.trim()
				? t.devices.warrantyStartAfterEnd
				: '',
		icon: isIconEmoji(iconEmoji) ? '' : t.devices.iconInvalid
	});
	const shown = (key: keyof typeof errors) => (submitted ? errors[key] : '');

	function submit(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		const first = (['name', 'purchaseDate', 'warrantyStart', 'warrantyEnd', 'icon'] as const).find(
			(k) => errors[k]
		);
		if (first) {
			const ids = {
				name: 'dev-name',
				purchaseDate: 'dev-purchase',
				warrantyEnd: 'dev-warranty',
				warrantyStart: 'dev-warranty-start',
				icon: 'dev-icon'
			};
			document.getElementById(ids[first])?.focus();
			return;
		}
		onsubmit({
			// Keep fields this form does not show.
			price_cents: start?.price_cents ?? null,
			currency: start?.currency ?? null,
			custom_fields: start?.custom_fields ?? {},
			name: name.trim(),
			brand: orNull(brand),
			// An emptied brand field clears the brand.
			brand_id: null,
			model: orNull(model),
			device_type: orNull(deviceType),
			category: orNull(category),
			location_id: locationId ? Number(locationId) : null,
			serial: orNull(serial),
			purchase_date: orNull(purchaseDate),
			warranty_end: orNull(warrantyEnd),
			warranty_start: orNull(warrantyStart),
			warranty_notes: orNull(warrantyNotes),
			seller: orNull(seller),
			icon_emoji: orNull(iconEmoji)
		});
	}
</script>

<form class="card" onsubmit={submit} novalidate data-testid="device-form">
	<TextField
		id="dev-name"
		label={t.devices.name}
		help={t.devices.nameHelp}
		bind:value={name}
		error={shown('name')}
		autocomplete="off"
	/>
	<div class="grid">
		<TextField
			id="dev-brand"
			label={t.devices.brand}
			bind:value={brand}
			list="dev-brands"
			autocomplete="off"
		/>
		<TextField
			id="dev-model"
			label={t.devices.model}
			bind:value={model}
			autocomplete="off"
			spellcheck="false"
		/>
		<TextField id="dev-type" label={t.devices.deviceType} bind:value={deviceType} />
		<TextField
			id="dev-category"
			label={t.devices.category}
			help={t.devices.categoryHelp}
			bind:value={category}
			list="dev-categories"
			autocomplete="off"
			oninput={categoryInput}
		/>
		<div class="field">
			<label for="dev-location">{t.devices.location}</label>
			<select id="dev-location" bind:value={locationId}>
				<option value="">{t.app.none}</option>
				{#each locationOptions(locations) as o (o.id)}
					<option value={String(o.id)}>{o.label}</option>
				{/each}
			</select>
		</div>
		<TextField
			id="dev-serial"
			label={t.devices.serial}
			bind:value={serial}
			autocomplete="off"
			spellcheck="false"
		/>
		<TextField
			id="dev-purchase"
			type="date"
			label={t.devices.purchaseDate}
			bind:value={purchaseDate}
			error={shown('purchaseDate')}
		/>
		<TextField id="dev-seller" label={t.devices.seller} bind:value={seller} />
		<TextField
			id="dev-warranty-start"
			type="date"
			label={t.devices.warrantyStart}
			help={t.devices.warrantyStartHelp}
			bind:value={warrantyStart}
			error={shown('warrantyStart')}
		/>
		<TextField
			id="dev-warranty"
			type="date"
			label={t.devices.warrantyEnd}
			bind:value={warrantyEnd}
			error={shown('warrantyEnd')}
		/>
	</div>
	<TextField
		id="dev-warranty-notes"
		label={t.devices.warrantyNotes}
		help={t.devices.warrantyNotesHelp}
		bind:value={warrantyNotes}
		maxlength={2000}
	/>
	<fieldset class="icon-field" data-testid="icon-field">
		<legend>{t.devices.icon}</legend>
		<p class="help">{t.devices.iconHelp}</p>
		<div class="emoji-grid">
			<button
				type="button"
				class="emoji-btn none"
				aria-pressed={!iconEmoji.trim()}
				onclick={() => (iconEmoji = '')}
				data-testid="icon-none"
			>
				{t.devices.iconNone}
			</button>
			{#each ICON_EMOJIS as e (e)}
				<button
					type="button"
					class="emoji-btn"
					aria-pressed={iconEmoji.trim() === e}
					aria-label={fmt(t.devices.iconPick, { emoji: e })}
					onclick={() => (iconEmoji = e)}
				>
					{e}
				</button>
			{/each}
		</div>
		<TextField
			id="dev-icon"
			label={t.devices.iconCustom}
			bind:value={iconEmoji}
			error={shown('icon')}
			autocomplete="off"
			spellcheck="false"
		/>
	</fieldset>
	<datalist id="dev-categories">
		{#each presets as p (p.id)}<option value={p.name}></option>{/each}
	</datalist>
	<datalist id="dev-brands">
		{#each brands as b (b.id)}<option value={b.name}></option>{/each}
	</datalist>
	<div class="form-actions">
		<button type="submit" class="btn btn-primary" disabled={busy}>
			{busy ? t.app.saving : submitLabel}
		</button>
		{#if oncancel}
			<button type="button" class="btn" onclick={oncancel} disabled={busy}>{t.app.cancel}</button>
		{/if}
	</div>
</form>

<style>
	.icon-field {
		border: 0;
		padding: 0;
		margin: 0.5rem 0 0;
		min-width: 0;
	}
	.icon-field legend {
		font-weight: 600;
		padding: 0;
	}
	.help {
		margin: 0.25rem 0 0.5rem;
		color: var(--mh-muted);
		font-size: 0.9rem;
	}
	.emoji-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(2.75rem, 1fr));
		gap: 0.35rem;
		margin-bottom: 0.5rem;
	}
	.emoji-btn {
		min-height: 2.75rem;
		font-size: 1.4rem;
		line-height: 1;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		background: transparent;
		color: var(--mh-text);
		cursor: pointer;
		padding: 0;
	}
	.emoji-btn.none {
		grid-column: 1 / -1;
		font-size: 0.95rem;
		padding: 0 0.75rem;
	}
	.emoji-btn[aria-pressed='true'] {
		border-color: var(--mh-primary-line);
		outline: 2px solid var(--mh-primary-line);
		outline-offset: -1px;
		background: var(--mh-honey-soft);
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		column-gap: 1rem;
	}
</style>
