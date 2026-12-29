<script lang="ts">
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { RecallMatch } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { highlight, safeUrl } from '#lib/recall.ts';

	interface Props {
		match: RecallMatch;
		/** The caller may confirm and dismiss. */
		canReview: boolean;
		/** The caller may restore a dismissed match (admins). */
		canRestore?: boolean;
		/** Show the device's name with a link (lists across devices). */
		showDevice?: boolean;
		/** After a decision (the parent reloads). */
		onchange?: (m: RecallMatch) => void;
	}

	let { match, canReview, canRestore = false, showDevice = false, onchange }: Props = $props();

	let busy = $state(false);
	let note = $state<{ kind: 'error'; text: string } | null>(null);

	const r = $derived(match.recall);
	const confirmed = $derived(match.status === 'confirmed');
	const dismissed = $derived(match.status === 'dismissed');
	const link = $derived(safeUrl(r.url));
	const headingId = $derived(`recall-${match.id}-h`);

	async function decide(kind: 'confirm' | 'dismiss' | 'restore') {
		if (busy) return;
		busy = true;
		note = null;
		try {
			const m =
				kind === 'confirm'
					? await api().confirmRecall(match.id)
					: kind === 'dismiss'
						? await api().dismissRecall(match.id)
						: await api().restoreRecall(match.id);
			// The parent reloads and says what happened.
			onchange?.(m);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			note = { kind: 'error', text: errorMessage(e) };
		} finally {
			busy = false;
		}
	}
</script>

{#snippet marked(text: string)}
	{#each highlight(text, match.matched) as p, i (i)}{#if p.mark}<mark>
				{p.text}
			</mark>{:else}{p.text}{/if}{/each}
{/snippet}

<article
	class="recall"
	class:confirmed
	aria-labelledby={headingId}
	data-testid="recall-card"
	data-status={match.status}
>
	<header>
		<p class="kind">
			{#if confirmed}
				<strong>{t.recalls.cardConfirmed}</strong>
			{:else if dismissed}
				<strong>{t.recalls.cardDismissed}</strong>
			{:else}
				<strong>{t.recalls.cardSuggested}</strong>
				<span class="chip" data-testid="recall-confidence">
					{t.recalls.confidence[match.confidence]}
				</span>
			{/if}
		</p>
		<h3 id={headingId}>{@render marked(r.title)}</h3>
		{#if showDevice}
			<p class="device">
				<a href={resolve('/device/[id]', { id: String(match.device_id) })}>{match.device_name}</a>
			</p>
		{/if}
	</header>

	<dl class="facts">
		{#if r.product}
			<dt>{t.recalls.product}</dt>
			<dd>{@render marked(r.product)}</dd>
		{/if}
		{#if r.model}
			<dt>{t.recalls.model}</dt>
			<dd class="mono">{@render marked(r.model)}</dd>
		{/if}
		{#if r.hazard}
			<dt>{t.recalls.hazard}</dt>
			<dd>{r.hazard}</dd>
		{/if}
		{#if r.remedy}
			<dt>{t.recalls.remedy}</dt>
			<dd>{r.remedy}</dd>
		{/if}
	</dl>

	{#if !confirmed}
		<p class="why" data-testid="recall-why">
			{t.recalls.basis[match.basis]}
			{#if match.matched.length}
				<span class="tokens">
					{#each match.matched as m (m)}<mark class="mono">{m}</mark>{/each}
				</span>
			{/if}
			{#if match.purchase_note}<br />{t.recalls.purchaseNote}{/if}
		</p>
	{/if}

	<p class="source">
		<span data-testid="recall-source">{fmt(t.recalls.source, { source: r.attribution })}</span>
		{#if r.recall_date}
			<span aria-hidden="true">·</span>
			<span>{fmt(t.recalls.recallDate, { date: r.recall_date })}</span>
		{/if}
		{#if link}
			<span aria-hidden="true">·</span>
			<a href={link} target="_blank" rel="noopener noreferrer external" data-testid="recall-link">
				{t.recalls.officialNotice}<span class="visually-hidden">
					{t.recalls.officialNoticeHidden}
				</span>
			</a>
		{/if}
	</p>
	<p class="disclaimer">{t.recalls.disclaimer}</p>

	{#if dismissed && canRestore}
		<div class="form-actions">
			<button
				type="button"
				class="btn small"
				disabled={busy}
				onclick={() => decide('restore')}
				data-testid="recall-restore"
			>
				{t.recalls.restore}
			</button>
		</div>
	{:else if canReview && !dismissed}
		<div class="form-actions">
			{#if !confirmed}
				<button
					type="button"
					class="btn btn-primary small"
					disabled={busy}
					onclick={() => decide('confirm')}
					data-testid="recall-confirm"
				>
					{t.recalls.confirm}
				</button>
			{/if}
			<button
				type="button"
				class="btn small"
				disabled={busy}
				onclick={() => decide('dismiss')}
				data-testid="recall-dismiss"
			>
				{confirmed ? t.recalls.remove : t.recalls.dismiss}
			</button>
		</div>
	{/if}
	{#if note}
		<p class="bad" role="alert">{note.text}</p>
	{/if}
</article>

<style>
	.recall {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.9rem 1rem;
		border: 1px solid var(--mh-line);
		border-left: 4px solid var(--mh-honey-deep);
		border-radius: var(--mh-radius);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		min-width: 0;
	}

	.recall.confirmed {
		border-left-color: var(--mh-danger);
		background: var(--mh-danger-soft);
	}

	header {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
	}

	.kind,
	.device,
	.source,
	.why,
	.disclaimer {
		margin: 0;
	}

	.kind {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
	}

	h3 {
		margin: 0;
		color: var(--mh-text);
		font-size: 15px;
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.chip {
		font-size: 12.5px;
		padding: 0.05rem 0.5rem;
		border-radius: 999px;
		border: 1px solid var(--mh-line);
		background: var(--mh-surface);
	}

	.facts {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.2rem 0.75rem;
		margin: 0;
		font-size: 14px;
	}

	.facts dt {
		font-weight: 600;
	}

	.facts dd {
		margin: 0;
		overflow-wrap: anywhere;
		min-width: 0;
	}

	@media (max-width: 520px) {
		.facts {
			grid-template-columns: 1fr;
		}

		.facts dd {
			margin-bottom: 0.3rem;
		}
	}

	mark {
		background: var(--mh-honey);
		color: var(--mh-ink, #1b1405);
		padding: 0 0.15em;
		border-radius: 3px;
	}

	.tokens {
		display: inline-flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}

	.source,
	.disclaimer,
	.why {
		font-size: 13.5px;
	}

	.source {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.5rem;
		overflow-wrap: anywhere;
	}

	.disclaimer {
		color: var(--mh-text);
		font-style: italic;
	}

	.bad {
		margin: 0;
		color: var(--mh-danger);
		font-weight: 600;
	}
</style>
