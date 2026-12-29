<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { UserChannel } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	let channels = $state<UserChannel[] | null>(null);
	let error = $state('');
	/** Address field values per channel. */
	let addresses = $state<Record<number, string>>({});
	let fieldErrors = $state<Record<number, string>>({});
	let saved = $state<number | null>(null);
	let busy = $state(false);

	async function load() {
		error = '';
		try {
			channels = await api().myNotifyChannels();
			addresses = Object.fromEntries(channels.map((c) => [c.channel_id, c.address ?? '']));
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.notify.mineError);
		}
	}

	onMount(() => {
		void load();
	});

	const hasAddress = (c: UserChannel) => c.kind === 'email' || c.kind === 'ntfy';

	function replace(next: UserChannel) {
		channels = (channels ?? []).map((c) => (c.channel_id === next.channel_id ? next : c));
	}

	async function save(c: UserChannel, on: boolean) {
		saved = null;
		fieldErrors = { ...fieldErrors, [c.channel_id]: '' };
		const address = (addresses[c.channel_id] ?? '').trim();
		if (on && c.kind === 'email' && !address) {
			fieldErrors = { ...fieldErrors, [c.channel_id]: t.notify.required };
			document.getElementById(`opt-addr-${c.channel_id}`)?.focus();
			return false;
		}
		busy = true;
		try {
			if (on) {
				replace(await api().optIn(c.channel_id, address || null));
			} else {
				await api().optOut(c.channel_id);
				replace({ ...c, subscribed: false });
			}
			saved = c.channel_id;
			return true;
		} catch (e) {
			if (!handleUnauthorized(e)) fieldErrors = { ...fieldErrors, [c.channel_id]: errorMessage(e) };
			return false;
		} finally {
			busy = false;
		}
	}
</script>

<section class="section" aria-labelledby="notify-h">
	<h2 id="notify-h">{t.notify.mineTitle}</h2>
	<div class="card" data-testid="my-notifications">
		{#if error}
			<StateMessage kind="error" message={error} onretry={load} />
		{:else if !channels}
			<StateMessage kind="loading" />
		{:else if !channels.length}
			<p class="muted">{t.notify.mineEmpty}</p>
		{:else}
			<p class="help intro">{t.notify.mineIntro}</p>
			<ul class="opts">
				{#each channels as c (c.channel_id)}
					<li data-testid="opt-in">
						<label class="check">
							<input
								type="checkbox"
								checked={c.subscribed}
								disabled={busy}
								onchange={async (e) => {
									const box = e.currentTarget;
									const ok = await save(c, box.checked);
									if (!ok) box.checked = c.subscribed;
								}}
							/>
							{fmt(t.notify.optIn, { name: c.name })}
							<span class="badge">{t.notify.kinds[c.kind]}</span>
						</label>
						{#if hasAddress(c)}
							<form
								class="addr"
								novalidate
								onsubmit={(e) => {
									e.preventDefault();
									void save(c, true);
								}}
							>
								<div class="field">
									<label for="opt-addr-{c.channel_id}">
										{c.kind === 'email' ? t.notify.address : t.notify.topic}
									</label>
									<input
										id="opt-addr-{c.channel_id}"
										type={c.kind === 'email' ? 'email' : 'text'}
										autocomplete={c.kind === 'email' ? 'email' : 'off'}
										bind:value={addresses[c.channel_id]}
										aria-invalid={fieldErrors[c.channel_id] ? true : undefined}
										aria-describedby={fieldErrors[c.channel_id]
											? `opt-addr-${c.channel_id}-error`
											: undefined}
									/>
									{#if fieldErrors[c.channel_id]}
										<span class="field-error" id="opt-addr-{c.channel_id}-error">
											{fieldErrors[c.channel_id]}
										</span>
									{/if}
								</div>
								{#if c.subscribed}
									<button type="submit" class="btn small" disabled={busy}>
										{t.notify.saveAddress}
									</button>
								{/if}
							</form>
						{:else if fieldErrors[c.channel_id]}
							<p class="alert" role="alert">{fieldErrors[c.channel_id]}</p>
						{/if}
						{#if saved === c.channel_id}
							<p class="saved" role="status">{t.notify.optSaved}</p>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</div>
</section>

<style>
	.intro {
		margin: 0 0 0.5rem;
	}

	.opts {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.opts li + li {
		border-top: 1px solid var(--mh-line-2);
		padding-top: 0.75rem;
	}

	.addr {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0 0.5rem;
		margin-left: 1.9rem;
	}

	.addr .field {
		flex: 1 1 14rem;
		margin-bottom: 0;
	}

	.saved {
		margin: 0.25rem 0 0 1.9rem;
		font-size: 13.5px;
		color: var(--mh-ok);
	}
</style>
