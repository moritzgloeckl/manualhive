<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { NotifyChannel, NotifyDelivery } from '#lib/api/types.ts';
	import NotifyChannelForm from '#lib/components/NotifyChannelForm.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import {
		buildConfig,
		destination,
		emptyForm,
		formFromChannel,
		hasSecret,
		isPersonal,
		type ChannelForm
	} from '#lib/notify.ts';

	let channels = $state<NotifyChannel[] | null>(null);
	let deliveries = $state<NotifyDelivery[]>([]);
	let switchedOff = $state(false);
	let error = $state('');
	let actionError = $state('');
	let busy = $state(false);

	let addForm = $state<ChannelForm>(emptyForm());
	let addKey = $state(0);
	let addError = $state('');

	let editing = $state<number | null>(null);
	let editForm = $state<ChannelForm>(emptyForm());
	let editError = $state('');

	/** Email channel whose "send test to" field is open. */
	let testFor = $state<number | null>(null);
	let testTo = $state('');

	interface Toast {
		kind: 'busy' | 'ok' | 'error';
		text: string;
	}
	let toast = $state<Toast | null>(null);
	let toastTimer: ReturnType<typeof setTimeout> | undefined;

	function showToast(next: Toast) {
		toast = next;
		clearTimeout(toastTimer);
		if (next.kind === 'ok') toastTimer = setTimeout(() => (toast = null), 8000);
	}

	async function load() {
		error = '';
		try {
			const [c, d, o] = await Promise.all([
				api().notifyChannels(),
				api().notifyDeliveries(20),
				api().outboundSettings()
			]);
			channels = c;
			deliveries = d;
			switchedOff = o.features.notifications === false;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.notify.error);
		}
	}

	onMount(() => {
		void load();
		return () => clearTimeout(toastTimer);
	});

	async function add() {
		busy = true;
		addError = '';
		try {
			const f = addForm;
			const c = await api().createNotifyChannel({
				name: f.name.trim(),
				kind: f.kind,
				config: buildConfig(f),
				secret: hasSecret(f.kind) && f.secret ? f.secret : undefined,
				events: f.events
			});
			showToast({ kind: 'ok', text: fmt(t.notify.added, { name: c.name }) });
			addForm = emptyForm();
			addKey += 1;
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) addError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function startEdit(c: NotifyChannel) {
		editing = c.id;
		editForm = formFromChannel(c);
		editError = '';
		await tick();
		document.getElementById(`edit-${c.id}-name`)?.focus();
	}

	async function saveEdit(c: NotifyChannel) {
		busy = true;
		editError = '';
		try {
			const f = editForm;
			const saved = await api().updateNotifyChannel(c.id, {
				name: f.name.trim(),
				config: buildConfig(f),
				events: f.events,
				...(f.secret ? { secret: f.secret } : {})
			});
			editing = null;
			showToast({ kind: 'ok', text: fmt(t.notify.saved, { name: saved.name }) });
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) editError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function run(f: () => Promise<unknown>) {
		busy = true;
		actionError = '';
		try {
			await f();
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function remove(c: NotifyChannel) {
		const ok = await confirmDestructive(
			fmt(t.notify.deleteConfirm, { name: c.name }),
			t.notify.delete
		);
		if (ok) await run(() => api().deleteNotifyChannel(c.id));
	}

	async function sendTest(c: NotifyChannel, to?: string) {
		showToast({ kind: 'busy', text: fmt(t.notify.testSending, { name: c.name }) });
		busy = true;
		try {
			const r = await api().testNotifyChannel(c.id, to);
			if (r.ok) {
				showToast({ kind: 'ok', text: fmt(t.notify.testOk, { name: c.name }) });
				testFor = null;
			} else {
				showToast({
					kind: 'error',
					text: fmt(t.notify.testFailed, { name: c.name, error: r.error ?? '' })
				});
			}
			await load();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			showToast({
				kind: 'error',
				text: fmt(t.notify.testFailed, { name: c.name, error: errorMessage(e) })
			});
		} finally {
			busy = false;
		}
	}

	async function test(c: NotifyChannel) {
		if (c.kind === 'email') {
			testFor = testFor === c.id ? null : c.id;
			await tick();
			document.getElementById(`test-to-${c.id}`)?.focus();
			return;
		}
		await sendTest(c);
	}

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
	const eventName = (e: string) => (t.notify.eventNames as Record<string, string>)[e] ?? e;
	const deliveryEvent = (e: string) => {
		const cat = e.startsWith('document.') ? e : e.split('.')[0];
		return (t.notify.eventNames as Record<string, string>)[cat] ?? e;
	};
</script>

<svelte:head>
	<title>{t.notify.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.notify.title}</h1>
	<p class="muted">{t.notify.intro}</p>
	<p><a href={resolve('/manage/ledger')}>{t.notify.ledgerLink}</a></p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !channels}
		<StateMessage kind="loading" />
	{:else}
		{#if switchedOff}
			<p class="alert" role="status">
				{t.notify.switchedOff}
				<a href={resolve('/manage/settings')}>{t.manage.settings}</a>
			</p>
		{/if}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if !channels.length}
			<StateMessage kind="empty" message={t.notify.empty} />
		{:else}
			<ul class="channels" aria-label={t.notify.list} data-testid="channels">
				{#each channels as c (c.id)}
					<li class="card channel" data-testid="channel" data-kind={c.kind}>
						{#if editing === c.id}
							<NotifyChannelForm
								bind:form={editForm}
								id="edit-{c.id}"
								title={fmt(t.notify.editTitle, { name: c.name })}
								submitLabel={t.notify.save}
								editing
								secretSet={c.secret_set}
								saved={formFromChannel(c)}
								{busy}
								error={editError}
								onsubmit={() => saveEdit(c)}
								oncancel={() => (editing = null)}
							/>
						{:else}
							<div class="head">
								<h2 class="name">{c.name}</h2>
								<span class="badge">{t.notify.kinds[c.kind]}</span>
								<span class="state" class:paused={!c.enabled}>
									{c.enabled ? t.notify.enabled : t.notify.paused}
								</span>
							</div>
							<p class="dest">{destination(c)}</p>
							<p class="row-sub">{c.events.map(eventName).join(' · ')}</p>
							<p class="row-sub">
								{#if isPersonal(c.kind)}
									{c.subscribers
										? fmt(t.notify.subscribers, { count: c.subscribers })
										: t.notify.noSubscribers}
								{/if}
								{#if c.last_sent_at}
									{#if isPersonal(c.kind)}·{/if}
									{fmt(t.notify.lastSent, { when: when(c.last_sent_at) })}
								{/if}
							</p>
							{#if c.last_error}
								<p class="bad">{fmt(t.notify.lastError, { error: c.last_error })}</p>
							{/if}
							<div class="tools">
								<button
									type="button"
									class="btn small btn-primary"
									disabled={busy}
									aria-label={fmt(t.notify.testLabel, { name: c.name })}
									aria-expanded={c.kind === 'email' ? testFor === c.id : undefined}
									onclick={() => test(c)}
								>
									{t.notify.test}
								</button>
								<button
									type="button"
									class="btn small"
									disabled={busy}
									aria-label={fmt(t.notify.editLabel, { name: c.name })}
									onclick={() => startEdit(c)}
								>
									{t.notify.edit}
								</button>
								<button
									type="button"
									class="btn small"
									disabled={busy}
									onclick={() =>
										run(() => api().updateNotifyChannel(c.id, { enabled: !c.enabled }))}
								>
									{c.enabled ? t.notify.pause : t.notify.resume}
								</button>
								<button
									type="button"
									class="btn small danger"
									disabled={busy}
									aria-label={fmt(t.notify.deleteLabel, { name: c.name })}
									onclick={() => remove(c)}
								>
									{t.notify.delete}
								</button>
							</div>
							{#if testFor === c.id}
								<form
									class="test-to"
									onsubmit={(e) => {
										e.preventDefault();
										void sendTest(c, testTo.trim());
									}}
								>
									<div class="field">
										<label for="test-to-{c.id}">{t.notify.testTo}</label>
										<input
											id="test-to-{c.id}"
											type="email"
											autocomplete="email"
											bind:value={testTo}
										/>
									</div>
									<button type="submit" class="btn small" disabled={busy || !testTo.trim()}>
										{t.notify.test}
									</button>
								</form>
							{/if}
						{/if}
					</li>
				{/each}
			</ul>
		{/if}

		<section class="section" aria-labelledby="add-h">
			<h2 id="add-h" class="visually-hidden">{t.notify.addTitle}</h2>
			{#key addKey}
				<NotifyChannelForm
					bind:form={addForm}
					id="new"
					title={t.notify.addTitle}
					submitLabel={t.notify.add}
					{busy}
					error={addError}
					onsubmit={add}
				/>
			{/key}
		</section>

		<section class="section" aria-labelledby="recent-h">
			<h2 id="recent-h">{t.notify.recentTitle}</h2>
			{#if !deliveries.length}
				<p class="muted">{t.notify.recentEmpty}</p>
			{:else}
				<ul class="rows" data-testid="deliveries">
					{#each deliveries as d (d.id)}
						<li class="card delivery" data-status={d.status}>
							<div class="line">
								<strong>{d.title}</strong>
								<span class="badge">{t.notify.status[d.status]}</span>
							</div>
							<span class="row-sub">
								{d.channel_name} · {deliveryEvent(d.event)} ·
								<time datetime={new Date(d.sent_at ?? d.created_at).toISOString()}>
									{when(d.sent_at ?? d.created_at)}
								</time>
								{#if d.status === 'pending' && d.attempts > 0}
									· {fmt(t.notify.retrying, { when: when(d.next_attempt_at) })}
								{/if}
							</span>
							{#if d.last_error && d.status !== 'sent'}
								<span class="bad">{d.last_error}</span>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

<div class="toast-slot" aria-live="polite">
	{#if toast}
		<div
			class="toast"
			class:error={toast.kind === 'error'}
			role={toast.kind === 'error' ? 'alert' : 'status'}
			data-testid="notify-toast"
			data-kind={toast.kind}
		>
			<span>{toast.text}</span>
			{#if toast.kind !== 'busy'}
				<button type="button" class="btn small" onclick={() => (toast = null)}>
					{t.app.dismiss}
				</button>
			{/if}
		</div>
	{/if}
</div>

<style>
	.channels {
		list-style: none;
		margin: 1rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.channel {
		padding: 0.9rem 1rem;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem 0.6rem;
	}

	.name {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.state {
		font-size: 12.5px;
		font-weight: 600;
		color: var(--mh-ok);
	}

	.state.paused {
		color: var(--mh-muted);
	}

	.dest {
		margin: 0;
		font-family: 'JetBrains Mono', ui-monospace, monospace;
		font-size: 13px;
		overflow-wrap: anywhere;
	}

	.row-sub {
		margin: 0;
	}

	.bad {
		margin: 0;
		color: var(--mh-danger);
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.tools {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		margin-top: 0.4rem;
	}

	.test-to {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0 0.5rem;
		margin-top: 0.5rem;
	}

	.test-to .field {
		flex: 1 1 14rem;
		margin-bottom: 0;
	}

	.delivery {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.75rem 1rem;
	}

	.line {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}

	.toast-slot {
		position: fixed;
		left: 50%;
		transform: translateX(-50%);
		bottom: 24px;
		z-index: 6;
		width: min(28rem, calc(100vw - 24px));
	}

	@media (max-width: 899px) {
		.toast-slot {
			bottom: calc(var(--mh-tabbar-h, 64px) + 8px);
		}
	}

	.toast {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 12px;
		padding: 10px 8px 10px 14px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-honey-line);
		border-left: 4px solid var(--mh-honey-deep);
		border-radius: var(--mh-radius);
		box-shadow: 0 6px 20px rgb(35 32 26 / 12%);
		font-size: 14px;
	}

	.toast.error {
		border-color: var(--mh-danger);
		background: var(--mh-danger-soft);
		color: var(--mh-danger);
	}

	.toast > span {
		flex: 1 1 0;
		min-width: 0;
	}
</style>
