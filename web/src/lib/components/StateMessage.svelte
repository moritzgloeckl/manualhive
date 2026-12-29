<script lang="ts">
	import { t } from '#lib/i18n/index.ts';

	let {
		kind,
		title,
		message,
		onretry
	}: {
		kind: 'loading' | 'error' | 'empty';
		title?: string;
		message?: string;
		onretry?: () => void;
	} = $props();
</script>

{#if kind === 'loading'}
	<p class="state loading" role="status">
		<span class="spinner" aria-hidden="true"></span>{message ?? t.app.loading}
	</p>
{:else if kind === 'error'}
	<div class="state card error" role="alert">
		{#if title}<h2>{title}</h2>{/if}
		<p>{message ?? t.errors.generic}</p>
		{#if onretry}
			<button type="button" class="btn" onclick={onretry}>{t.app.retry}</button>
		{/if}
	</div>
{:else}
	<div class="state card empty">
		{#if title}<h2>{title}</h2>{/if}
		{#if message}<p>{message}</p>{/if}
	</div>
{/if}

<style>
	.state {
		margin: 1rem 0;
	}

	.loading {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		color: var(--mh-muted);
		font-weight: 600;
	}

	.error {
		border: 1px solid var(--mh-danger);
	}

	.error p {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.empty p:last-child,
	.error p:last-child {
		margin-bottom: 0;
	}

	.spinner {
		width: 1.25rem;
		height: 1.25rem;
		border: 1px solid var(--mh-line);
		border-top-color: var(--mh-text);
		border-radius: 50%;
	}

	@media (prefers-reduced-motion: no-preference) {
		.spinner {
			animation: spin 0.8s linear infinite;
		}
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
