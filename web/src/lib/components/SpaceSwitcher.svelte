<script lang="ts">
	import { invalidateAll } from '$app/navigation';
	import { t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { shell } from '#lib/shell.svelte.ts';

	let { id }: { id: string } = $props();

	async function change(e: Event) {
		const v = (e.currentTarget as HTMLSelectElement).value;
		session.chooseSpace(v === '' ? null : Number(v));
		await invalidateAll();
		void shell.refresh();
	}
</script>

<!-- Only for users with more than one space. -->
{#if session.multiSpace}
	<div class="space-switcher" data-testid="space-switcher">
		<label for={id}>{t.spaces.switcher}</label>
		<select {id} value={session.space === null ? '' : String(session.space)} onchange={change}>
			<option value="">{t.spaces.all}</option>
			{#each session.spaces as s (s.id)}
				<option value={String(s.id)}>{s.name}</option>
			{/each}
		</select>
	</div>
{/if}

<style>
	.space-switcher {
		display: flex;
		flex-direction: column;
		gap: 4px;
		margin: 0 0 12px;
	}
	label {
		font-size: 0.8rem;
		color: var(--mh-muted);
	}
	select {
		min-height: 44px;
		width: 100%;
	}
</style>
