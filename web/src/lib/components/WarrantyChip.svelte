<script lang="ts">
	import { warrantyChip } from '#lib/device.ts';
	import { plural, t } from '#lib/i18n/index.ts';

	let {
		device
	}: {
		device: {
			warranty_end: string | null;
			warranty_start?: string | null;
			purchase_date: string | null;
		};
	} = $props();

	const chip = $derived(warrantyChip(device));
	const label = $derived(
		!chip
			? ''
			: chip.state === 'expired'
				? t.warrantyChip.expired
				: chip.days === 0
					? t.warrantyChip.endsToday
					: plural(chip.days, t.warrantyChip.endsSoonOne, t.warrantyChip.endsSoon)
	);
</script>

{#if chip}
	<span
		class="wchip"
		class:expired={chip.state === 'expired'}
		data-testid="warranty-chip"
		data-state={chip.state}
	>
		{label}
	</span>
{/if}

<style>
	.wchip {
		align-self: flex-start;
		display: inline-block;
		margin-top: 6px;
		padding: 1px 7px;
		font-size: 12.5px;
		font-weight: 600;
		color: var(--mh-text);
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius-chip);
	}

	.wchip.expired {
		color: var(--mh-danger);
		background: var(--mh-danger-soft);
		border-color: transparent;
	}
</style>
