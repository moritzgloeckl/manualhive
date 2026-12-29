<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { DeviceRecalls, RecallMatch } from '#lib/api/types.ts';
	import RecallCard from '#lib/components/RecallCard.svelte';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';

	interface Props {
		deviceId: number;
	}

	let { deviceId }: Props = $props();

	let data = $state<DeviceRecalls | null>(null);
	/** What the last decision did (the card itself may be gone). */
	let message = $state('');

	async function load(id: number) {
		try {
			data = await api().deviceRecalls(id);
		} catch (e) {
			// Recalls are an addition to the page: a failure hides them.
			if (handleUnauthorized(e)) return;
			data = null;
		}
	}

	$effect(() => {
		void load(deviceId);
	});
</script>

{#if data && data.items.length}
	<section class="recalls" aria-label={t.recalls.regionLabel} data-testid="device-recalls">
		{#each data.items as m (m.id)}
			<RecallCard
				match={m}
				canReview={data.can_review}
				onchange={(d: RecallMatch) => {
					message = d.status === 'confirmed' ? t.recalls.confirmed : t.recalls.dismissed;
					void load(deviceId);
				}}
			/>
		{/each}
	</section>
{/if}
{#if message}
	<p class="ok" role="status" data-testid="recall-decided">{message}</p>
{/if}

<style>
	.ok {
		color: var(--mh-ok);
		font-weight: 600;
		margin: 0.5rem 0;
	}

	.recalls {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		margin: 0.75rem 0 1rem;
	}
</style>
