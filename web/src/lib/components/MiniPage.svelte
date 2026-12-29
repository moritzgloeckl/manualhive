<script lang="ts">
	/** A tiny placeholder of a manual page (decorative). */
	let {
		width = 34,
		height = 44,
		mark = 3
	}: { width?: number; height?: number; mark?: number } = $props();
	const rows = [60, 100, 90, 100, 80, 95, 70];
</script>

<span class="minipage" style:width="{width}px" style:height="{height}px" aria-hidden="true">
	{#each rows as w, i (i)}
		<span class:head={i === 0} class:hl={i === mark} style:width="{i === mark ? 100 : w}%"></span>
	{/each}
</span>

<style>
	.minipage {
		flex: none;
		display: flex;
		flex-direction: column;
		gap: 3px;
		padding: 6px 5px;
		overflow: hidden;
		background: var(--mh-paper);
		border: 1px solid var(--mh-line);
		border-radius: 3px;
	}

	span > span {
		flex: none;
		height: 2px;
		background: #e1dbcf;
	}

	.head {
		height: 3px;
		background: #5a5347;
	}

	.hl {
		height: 4px;
		background: #f6c95c;
	}
</style>
