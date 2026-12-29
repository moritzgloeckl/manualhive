<script lang="ts">
	import { resolve } from '$app/paths';
	import { t } from '#lib/i18n/index.ts';
</script>

<svelte:head>
	<title>{t.errors.forbiddenTitle} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<div class="card" data-testid="forbidden">
		<h1>{t.errors.forbiddenTitle}</h1>
		<p>{t.errors.forbidden}</p>
		<p class="actions">
			<a class="btn btn-primary" href={resolve('/')}>{t.app.backHome}</a>
			<a class="btn" href={resolve('/browse')}>{t.app.navBrowse}</a>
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
