<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';
	import type { ShareLinkRestore } from '#lib/api/types.ts';
	import { restoreNotice } from '#lib/sharelinks.ts';

	// Share links, admins: the on/off switch (off by default).

	let loaded = $state(false);
	let loadError = $state('');
	let enabled = $state(false);
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');
	let lastRestore = $state<ShareLinkRestore | null>(null);

	async function load() {
		loadError = '';
		try {
			const s = await api().shareLinkSettings();
			enabled = s.enabled;
			lastRestore = s.last_restore ?? null;
			loaded = true;
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e);
		}
	}

	onMount(() => {
		void load();
	});

	async function dismissRestore() {
		error = '';
		busy = true;
		try {
			await api().dismissShareLinkRestore();
			lastRestore = null;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		error = '';
		notice = '';
		busy = true;
		try {
			enabled = (await api().setShareLinkSettings({ enabled })).enabled;
			notice = t.shareLinks.settingsSaved;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="section" aria-labelledby="share-links-h">
	<h2 id="share-links-h">{t.shareLinks.settingsTitle}</h2>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !loaded}
		<StateMessage kind="loading" />
	{:else}
		<form class="card" onsubmit={save} novalidate data-testid="share-link-settings">
			<p class="muted">{t.shareLinks.settingsIntro}</p>
			{#if lastRestore}
				<div class="notice restore" data-testid="share-link-restore-notice">
					<p>{restoreNotice(lastRestore)}</p>
					<button
						type="button"
						class="btn btn-ghost"
						aria-label={t.shareLinks.restoreDismissLabel}
						disabled={busy}
						onclick={dismissRestore}
					>
						{t.shareLinks.restoreDismiss}
					</button>
				</div>
			{/if}
			<label class="check">
				<input type="checkbox" bind:checked={enabled} />
				<strong>{t.shareLinks.settingsEnable}</strong>
			</label>
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice}<p class="notice" role="status">{notice}</p>{/if}
			<button type="submit" class="btn btn-primary" disabled={busy}>
				{busy ? t.app.saving : t.shareLinks.settingsSave}
			</button>
		</form>
	{/if}
</section>

<style>
	.restore {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-start;
		gap: 0.5rem;
	}
	.restore p {
		flex: 1 1 16rem;
		margin: 0;
	}
</style>
