<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.ts';

	const message = $derived(
		page.status === 404 ? t.errors.notFound : (page.error?.message ?? t.errors.generic)
	);
	const title = $derived(t.errors.title);
</script>

<svelte:head>
	<title>{title} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<div class="card" role="alert" data-status={page.status}>
		<h1>{title}</h1>
		<p>{message}</p>
		<p class="actions">
			{#if page.status !== 404}
				<button type="button" class="btn btn-primary" onclick={() => location.reload()}>
					{t.app.retry}
				</button>
			{/if}
			<a class="btn" href={resolve('/')}>{t.app.backHome}</a>
		</p>
	</div>
</div>

<style>
	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		margin-bottom: 0;
	}
</style>
