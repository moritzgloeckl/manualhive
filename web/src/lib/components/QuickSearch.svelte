<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { rememberSearch } from '#lib/home.ts';
	import { t } from '#lib/i18n/index.ts';
	import Icon from './Icon.svelte';

	/** The compact search in the sidebar and phone top bar: Enter opens the results. */
	let { id }: { id: string } = $props();
	let q = $state('');

	function submit(e: SubmitEvent) {
		e.preventDefault();
		const term = q.trim();
		if (!term) return;
		rememberSearch(term);
		q = '';
		void goto(resolve('/search') + `?q=${encodeURIComponent(term)}`);
	}
</script>

<form role="search" class="quick" onsubmit={submit}>
	<label for={id} class="visually-hidden">{t.app.quickSearch}</label>
	<span class="glass"><Icon name="search" size={16} /></span>
	<input
		{id}
		type="search"
		name="q"
		bind:value={q}
		placeholder={t.app.quickSearchPlaceholder}
		autocomplete="off"
		autocapitalize="off"
		spellcheck="false"
		enterkeyhint="search"
		aria-keyshortcuts="/"
		data-global-search
	/>
	<kbd aria-hidden="true" title={t.app.searchShortcut}>/</kbd>
</form>

<style>
	.quick {
		position: relative;
		display: flex;
		align-items: center;
	}

	.glass {
		position: absolute;
		left: 10px;
		color: var(--mh-muted);
		pointer-events: none;
	}

	input {
		min-height: 36px;
		height: 36px;
		padding: 0 32px 0 32px;
		font-size: 14px;
		border-color: var(--mh-line);
		background: var(--mh-surface);
	}

	input::-webkit-search-cancel-button {
		appearance: none;
	}

	kbd {
		position: absolute;
		right: 8px;
		font-size: 11.5px;
		color: var(--mh-muted);
		background: var(--mh-bg);
		border: 1px solid var(--mh-line);
		border-radius: 5px;
		padding: 0 6px;
		pointer-events: none;
	}

	@media (pointer: coarse), (max-width: 899.98px) {
		input {
			min-height: 44px;
			height: 44px;
			font-size: 16px;
		}

		kbd {
			display: none;
		}
	}

	@media (max-width: 899.98px) {
		kbd {
			display: none;
		}
	}
</style>
