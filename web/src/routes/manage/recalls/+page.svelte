<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { RecallList, RecallStatus } from '#lib/api/types.ts';
	import RecallCard from '#lib/components/RecallCard.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let suggested = $state<RecallList | null>(null);
	let confirmedList = $state<RecallList | null>(null);
	let dismissedList = $state<RecallList | null>(null);
	let status = $state<RecallStatus | null>(null);
	let loadError = $state('');
	let message = $state('');

	let on = $state(false);
	let cpsc = $state(true);
	let eu = $state(true);
	let saving = $state(false);
	let saveNote = $state<{ kind: 'ok' | 'error'; text: string } | null>(null);
	let checkNote = $state<{ kind: 'ok' | 'error'; text: string } | null>(null);
	let checking = $state(false);
	let poll: ReturnType<typeof setTimeout> | null = null;

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

	function fill(s: RecallStatus) {
		status = s;
		on = s.enabled;
		cpsc = s.settings.cpsc;
		eu = s.settings.safety_gate;
	}

	async function loadLists() {
		const [s, c, d] = await Promise.all([
			api().recalls('suggested'),
			api().recalls('confirmed'),
			session.isAdmin ? api().recalls('dismissed') : null
		]);
		suggested = s;
		confirmedList = c;
		dismissedList = d;
	}

	async function load() {
		loadError = '';
		try {
			await Promise.all([loadLists(), session.isAdmin ? api().recallStatus().then(fill) : null]);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.recalls.error);
		}
	}

	onMount(load);

	onDestroy(() => {
		if (poll) clearTimeout(poll);
	});

	/** While a check runs, look again every few seconds. */
	function watch() {
		if (poll) clearTimeout(poll);
		poll = setTimeout(() => void refresh(), 2000);
	}

	async function refresh() {
		try {
			const s = await api().recallStatus();
			status = s;
			if (s.running) watch();
			else await loadLists();
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	async function save(event: SubmitEvent) {
		event.preventDefault();
		if (saving) return;
		saving = true;
		saveNote = null;
		try {
			await api().setOutboundSettings({ features: { recall: on } });
			fill(await api().setRecallSettings({ cpsc, safety_gate: eu }));
			saveNote = { kind: 'ok', text: t.recalls.saved };
			if (suggested) suggested.enabled = on;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			saveNote = { kind: 'error', text: errorMessage(e) };
		} finally {
			saving = false;
		}
	}

	async function checkNow() {
		if (checking) return;
		checking = true;
		checkNote = null;
		try {
			await api().checkRecalls();
			checkNote = { kind: 'ok', text: t.recalls.checkStarted };
			if (status) status.running = true;
			watch();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			const soon = e instanceof ApiError && e.code === 'rate_limited';
			checkNote = { kind: 'error', text: soon ? t.recalls.checkTooSoon : errorMessage(e) };
		} finally {
			checking = false;
		}
	}

	async function decided(m: { status: string }) {
		message =
			m.status === 'confirmed'
				? t.recalls.confirmed
				: m.status === 'suggested'
					? t.recalls.restored
					: t.recalls.dismissed;
		try {
			await loadLists();
		} catch (e) {
			handleUnauthorized(e);
		}
	}
</script>

<svelte:head><title>{t.recalls.title} · {t.app.name}</title></svelte:head>

<div class="container">
	<h1>{t.recalls.title}</h1>
	<p class="muted">{t.recalls.intro}</p>
	<p class="disclaimer">{t.recalls.disclaimer}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !suggested || !confirmedList || (session.isAdmin && !status)}
		<StateMessage kind="loading" />
	{:else}
		{#if !suggested.enabled}
			<p class="notice" role="status" data-testid="recalls-off">{t.recalls.off}</p>
		{/if}

		{#if message}<p class="ok" role="status" data-testid="recall-decided">{message}</p>{/if}

		<section class="section" aria-labelledby="suggested-h">
			<h2 id="suggested-h">{t.recalls.suggestionsTitle}</h2>
			{#if suggested.items.length}
				<div class="cards" data-testid="recall-suggestions">
					{#each suggested.items as m (m.id)}
						<RecallCard match={m} canReview showDevice onchange={decided} />
					{/each}
				</div>
			{:else}
				<p class="muted" data-testid="recall-none">{t.recalls.noSuggestions}</p>
			{/if}
		</section>

		{#if confirmedList.items.length}
			<section class="section" aria-labelledby="confirmed-h">
				<h2 id="confirmed-h">{t.recalls.confirmedTitle}</h2>
				<div class="cards" data-testid="recall-confirmed">
					{#each confirmedList.items as m (m.id)}
						<RecallCard match={m} canReview showDevice onchange={decided} />
					{/each}
				</div>
			</section>
		{/if}

		{#if dismissedList?.items.length}
			<section class="section" aria-labelledby="dismissed-h">
				<h2 id="dismissed-h">{t.recalls.dismissedTitle}</h2>
				<p class="muted small">{t.recalls.dismissedHelp}</p>
				<div class="cards" data-testid="recall-dismissed">
					{#each dismissedList.items as m (m.id)}
						<RecallCard match={m} canReview={false} canRestore showDevice onchange={decided} />
					{/each}
				</div>
			</section>
		{/if}

		{#if session.isAdmin && status}
			<section class="card block" aria-labelledby="switch-h">
				<h2 id="switch-h">{t.recalls.switchTitle}</h2>
				<form onsubmit={save} novalidate data-testid="recall-settings">
					<label class="check">
						<input
							type="checkbox"
							bind:checked={on}
							aria-describedby="recall-switch-help"
							data-testid="recall-switch"
						/>
						<strong>{t.recalls.switchLabel}</strong>
					</label>
					<span class="help muted" id="recall-switch-help">{t.recalls.switchHelp}</span>

					<fieldset>
						<legend>{t.recalls.sourcesTitle}</legend>
						{#each status.sources as src (src.source)}
							<div class="src" data-testid="recall-source-{src.source}">
								<label class="check">
									{#if src.source === 'cpsc'}
										<input type="checkbox" bind:checked={cpsc} />
										<span>{t.recalls.sourceCpsc}</span>
									{:else}
										<input type="checkbox" bind:checked={eu} aria-describedby="recall-eu-help" />
										<span>{t.recalls.sourceEu}</span>
									{/if}
								</label>
								{#if src.source === 'safety_gate'}
									<span class="help muted" id="recall-eu-help">{t.recalls.sourceEuHelp}</span>
								{/if}
								<span class="state" data-testid="recall-source-state">
									{#if !src.enabled}
										{t.recalls.sourceOff}
									{:else if !src.available && src.last_error}
										<span class="bad">{fmt(t.recalls.unavailable, { error: src.last_error })}</span>
										{src.last_success_at
											? fmt(t.recalls.lastSuccess, { date: when(src.last_success_at) })
											: t.recalls.neverSucceeded}
									{:else if src.last_success_at}
										{fmt(t.recalls.available, { date: when(src.last_success_at) })}
									{:else}
										{t.recalls.neverRun}
									{/if}
								</span>
							</div>
						{/each}
					</fieldset>

					<div class="form-actions">
						<button type="submit" class="btn btn-primary" disabled={saving}>
							{saving ? t.app.saving : t.recalls.save}
						</button>
						{#if saveNote}
							<span
								class={saveNote.kind === 'error' ? 'bad' : 'ok'}
								role={saveNote.kind === 'error' ? 'alert' : 'status'}
							>
								{saveNote.text}
							</span>
						{/if}
					</div>
				</form>

				<div class="run">
					<p class="muted small" data-testid="recall-run">
						{#if status.running}
							{t.recalls.running}
						{:else if status.waiting}
							<span data-testid="recall-waiting">{t.recalls.waiting}</span>
						{:else if status.last_run_at}
							{fmt(t.recalls.lastRun, { date: when(status.last_run_at) })}
							{#if status.next_run_at && status.enabled}
								· {fmt(t.recalls.nextRun, { date: when(status.next_run_at) })}
							{/if}
						{:else}
							{t.recalls.neverRun}
						{/if}
						· {fmt(t.recalls.stored, { count: status.stored })}
					</p>
					{#if status.enabled}
						<div class="form-actions">
							<button
								type="button"
								class="btn"
								disabled={checking || status.running}
								onclick={checkNow}
								data-testid="recall-check"
							>
								{t.recalls.checkNow}
							</button>
							{#if checkNote}
								<span
									class={checkNote.kind === 'error' ? 'bad' : 'ok'}
									role={checkNote.kind === 'error' ? 'alert' : 'status'}
									data-testid="recall-check-note"
								>
									{checkNote.text}
								</span>
							{/if}
						</div>
					{/if}
					<p class="muted small">
						<a href={resolve('/manage/ledger')}>{t.settings.ledgerLink}</a>
					</p>
				</div>
			</section>
		{/if}

		<p class="muted small attribution">
			{t.recalls.attributionCpsc}
			{t.recalls.attributionEu}
		</p>
	{/if}
</div>

<style>
	.cards {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.disclaimer {
		font-size: 14px;
	}

	.block {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
		padding: 1rem;
		margin: 1.5rem 0 1rem;
	}

	.block h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	fieldset {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.6rem 0.8rem;
		margin: 0.25rem 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
		min-width: 0;
	}

	legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}

	.src {
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		min-width: 0;
	}

	.state {
		font-size: 13.5px;
		overflow-wrap: anywhere;
	}

	.check {
		display: flex;
		gap: 0.5rem;
		align-items: flex-start;
	}

	.small {
		font-size: 13.5px;
	}

	.run p {
		margin: 0.25rem 0;
	}

	.attribution {
		margin-top: 1.5rem;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
