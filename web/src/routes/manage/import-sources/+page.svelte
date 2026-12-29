<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { ImportPollReport, ImportSource, ImportSourceName } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import {
		EMAIL_PORT,
		emailConfig,
		emailForm,
		emailProblems,
		health,
		type EmailForm
	} from '#lib/sources.ts';

	let sources = $state<ImportSource[] | null>(null);
	let loadError = $state('');
	let busy = $state<'' | ImportSourceName>('');
	let message = $state<{ kind: 'ok' | 'error'; text: string; for: ImportSourceName } | null>(null);

	// Watch folder form.
	let watchEnabled = $state(true);
	let watchDir = $state('');
	let watchInterval = $state('10');
	let watchError = $state('');

	// E-mail form.
	let mail = $state<EmailForm>(emailForm(undefined));
	let mailSubmitted = $state(false);
	let mailError = $state('');

	const watch = $derived(sources?.find((s) => s.source === 'watch'));
	const email = $derived(sources?.find((s) => s.source === 'email'));
	const problems = $derived(emailProblems(mail, email?.secret_set ?? false));
	const shown = (k: keyof EmailForm) => {
		const p = mailSubmitted ? problems[k] : undefined;
		return p === 'required' ? t.sources.email.required : p ? t.sources.email.invalid : '';
	};

	function fill(list: ImportSource[]) {
		sources = list;
		const w = list.find((s) => s.source === 'watch');
		if (w) {
			watchEnabled = w.enabled;
			watchDir = typeof w.config.dir === 'string' ? w.config.dir : '';
			watchInterval = String(
				typeof w.config.interval_secs === 'number' ? w.config.interval_secs : 10
			);
		}
		mail = emailForm(list.find((s) => s.source === 'email'));
	}

	async function load() {
		loadError = '';
		try {
			fill(await api().importSources());
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.sources.loadError);
		}
	}

	async function refresh() {
		try {
			sources = await api().importSources();
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	onMount(() => {
		void load();
	});

	async function saveWatch(e: SubmitEvent) {
		e.preventDefault();
		busy = 'watch';
		watchError = '';
		message = null;
		try {
			const config: Record<string, unknown> = {};
			if (watch?.dir?.from !== 'env' && watchDir.trim()) config.dir = watchDir.trim();
			const n = Number(watchInterval);
			if (watchInterval.trim() && Number.isFinite(n)) config.interval_secs = Math.round(n);
			await api().updateImportSource('watch', { enabled: watchEnabled, config });
			message = { kind: 'ok', text: t.sources.saved, for: 'watch' };
			await load();
		} catch (err) {
			if (!handleUnauthorized(err)) watchError = errorMessage(err);
		} finally {
			busy = '';
		}
	}

	async function saveMail(e: SubmitEvent) {
		e.preventDefault();
		mailSubmitted = true;
		const first = Object.keys(problems)[0];
		if (first) {
			document.getElementById(`mail-${first}`)?.focus();
			return;
		}
		busy = 'email';
		mailError = '';
		message = null;
		try {
			await api().updateImportSource('email', {
				enabled: mail.enabled,
				config: emailConfig(mail),
				...(mail.password ? { secret: mail.password } : {})
			});
			mailSubmitted = false;
			message = { kind: 'ok', text: t.sources.saved, for: 'email' };
			await load();
		} catch (err) {
			if (!handleUnauthorized(err)) mailError = errorMessage(err);
		} finally {
			busy = '';
		}
	}

	function pollText(r: ImportPollReport): string {
		if (!r.ran) return r.error ?? t.sources.pollOff;
		let text = fmt(t.sources.polled, {
			imported: r.imported,
			duplicates: r.duplicates,
			failed: r.failed
		});
		if (r.waiting) text += ' ' + fmt(t.sources.pollWaiting, { count: r.waiting });
		if (r.error) text += ' ' + r.error;
		return text;
	}

	async function poll(source: ImportSourceName) {
		busy = source;
		message = null;
		try {
			const r = await api().pollImportSource(source);
			message = { kind: r.error ? 'error' : 'ok', text: pollText(r), for: source };
			await refresh();
		} catch (err) {
			if (!handleUnauthorized(err))
				message = { kind: 'error', text: errorMessage(err), for: source };
		} finally {
			busy = '';
		}
	}

	function changeTls(mode: EmailForm['tls']) {
		if (!mail.port || mail.port === EMAIL_PORT[mail.tls]) mail.port = EMAIL_PORT[mode];
		mail.tls = mode;
	}

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
</script>

<svelte:head>
	<title>{t.sources.title} · {t.app.name}</title>
</svelte:head>

{#snippet status(s: ImportSource, name: string)}
	{@const h = health(s)}
	<div class="status" data-testid="source-status-{s.source}">
		<span class="badge state-{h}">{t.sources.health[h]}</span>
		<p class="row-sub">
			{#if s.last_poll_at}
				{fmt(t.sources.lastPoll, { when: when(s.last_poll_at) })}{#if s.last_import_at}
					· {fmt(t.sources.lastImport, { when: when(s.last_import_at) })}{/if}
			{:else}
				{t.sources.neverPolled}
			{/if}
		</p>
		<p class="row-sub" data-testid="source-counts-{s.source}">
			{fmt(t.sources.counts, {
				imported: s.imported,
				duplicates: s.duplicates,
				failed: s.failed
			})}{#if s.source === 'email'}
				· {fmt(t.sources.ignoredCount, { ignored: s.ignored })}{/if}
		</p>
		{#if s.last_error}
			<p class="bad">{fmt(t.sources.lastError, { error: s.last_error })}</p>
		{/if}
		<div class="tools">
			<button
				type="button"
				class="btn small"
				disabled={!!busy || !s.enabled}
				aria-label={fmt(t.sources.pollNowLabel, { name })}
				onclick={() => poll(s.source)}
			>
				{busy === s.source ? t.sources.polling : t.sources.pollNow}
			</button>
		</div>
		{#if message && message.for === s.source}
			<p
				class={message.kind === 'error' ? 'bad' : 'ok'}
				role={message.kind === 'error' ? 'alert' : 'status'}
				data-testid="source-message-{s.source}"
			>
				{message.text}
			</p>
		{/if}
	</div>
{/snippet}

<div class="container">
	<h1>{t.sources.title}</h1>
	<p class="muted">{t.sources.intro}</p>
	<p><a href={resolve('/manage/ledger')}>{t.sources.ledgerLink}</a></p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !sources || !watch || !email}
		<StateMessage kind="loading" />
	{:else}
		<section class="card source" aria-labelledby="watch-h" data-testid="source-watch">
			<h2 id="watch-h">{t.sources.watch.title}</h2>
			<p class="muted">{t.sources.watch.help}</p>
			{@render status(watch, t.sources.watch.name)}
			<dl class="facts">
				<dt>{t.sources.watch.folder}</dt>
				<dd class="mono" data-testid="watch-dir">{watch.dir?.path}</dd>
			</dl>
			{#if watch.dir?.from === 'env'}
				<p class="row-sub">{t.sources.watch.fromEnv}</p>
			{:else if watch.dir?.from === 'default'}
				<p class="row-sub">{t.sources.watch.fromDefault}</p>
			{/if}
			<form onsubmit={saveWatch} novalidate>
				{#if watchError}<p class="alert" role="alert">{watchError}</p>{/if}
				<label class="check">
					<input type="checkbox" bind:checked={watchEnabled} />
					{t.sources.watch.enabled}
				</label>
				{#if watch.dir?.from !== 'env'}
					<TextField
						id="watch-dir-input"
						label={t.sources.watch.custom}
						help={t.sources.watch.customHelp}
						bind:value={watchDir}
						autocomplete="off"
					/>
				{/if}
				<TextField
					id="watch-interval"
					label={t.sources.watch.interval}
					type="text"
					inputmode="numeric"
					bind:value={watchInterval}
				/>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary" disabled={!!busy}>
						{t.sources.save}
					</button>
				</div>
			</form>
		</section>

		<section class="card source" aria-labelledby="mail-h" data-testid="source-email">
			<h2 id="mail-h">{t.sources.email.title}</h2>
			<p class="muted">{t.sources.email.help}</p>
			{#if email.switched_on === false}
				<p class="alert" role="status">
					{t.sources.email.switchedOff}
					<a href={resolve('/manage/settings')}>{t.manage.settings}</a>
				</p>
			{/if}
			{@render status(email, t.sources.email.name)}
			<form onsubmit={saveMail} novalidate data-testid="email-form">
				{#if mailError}<p class="alert" role="alert">{mailError}</p>{/if}
				<label class="check">
					<input id="mail-enabled" type="checkbox" bind:checked={mail.enabled} />
					{t.sources.email.enabled}
				</label>
				<TextField
					id="mail-host"
					label={t.sources.email.host}
					help={t.sources.email.hostHelp}
					bind:value={mail.host}
					error={shown('host')}
					autocomplete="off"
				/>
				<div class="pair">
					<div class="field">
						<label for="mail-tls">{t.sources.email.tls}</label>
						<select
							id="mail-tls"
							value={mail.tls}
							onchange={(e) => changeTls(e.currentTarget.value as EmailForm['tls'])}
						>
							<option value="tls">{t.sources.email.tlsOptions.tls}</option>
							<option value="starttls">{t.sources.email.tlsOptions.starttls}</option>
						</select>
					</div>
					<TextField
						id="mail-port"
						label={t.sources.email.port}
						type="text"
						inputmode="numeric"
						placeholder={EMAIL_PORT[mail.tls]}
						bind:value={mail.port}
						error={shown('port')}
					/>
				</div>
				<TextField
					id="mail-username"
					label={t.sources.email.username}
					bind:value={mail.username}
					error={shown('username')}
					autocomplete="off"
				/>
				<TextField
					id="mail-password"
					label={t.sources.email.password}
					type="password"
					help={email.secret_set ? t.sources.email.passwordSet : ''}
					bind:value={mail.password}
					error={shown('password')}
					autocomplete="new-password"
				/>
				<TextField
					id="mail-mailbox"
					label={t.sources.email.mailbox}
					bind:value={mail.mailbox}
					autocomplete="off"
				/>
				<TextField
					id="mail-senders"
					label={t.sources.email.senders}
					help={t.sources.email.sendersHelp}
					multiline
					bind:value={mail.senders}
					error={shown('senders')}
				/>
				<fieldset class="choice">
					<legend>{t.sources.email.after}</legend>
					{#each ['flag', 'move'] as const as a (a)}
						<label class="check">
							<input type="radio" name="mail-after" value={a} bind:group={mail.after} />
							{t.sources.email.afterOptions[a]}
						</label>
					{/each}
				</fieldset>
				{#if mail.after === 'move'}
					<TextField
						id="mail-moveTo"
						label={t.sources.email.moveTo}
						bind:value={mail.moveTo}
						error={shown('moveTo')}
						autocomplete="off"
					/>
				{/if}
				<TextField
					id="mail-intervalMinutes"
					label={t.sources.email.interval}
					type="text"
					inputmode="numeric"
					bind:value={mail.intervalMinutes}
					error={shown('intervalMinutes')}
				/>
				<label class="check">
					<input type="checkbox" bind:checked={mail.importLinks} />
					{t.sources.email.importLinks}
				</label>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary" disabled={!!busy}>
						{t.sources.save}
					</button>
				</div>
			</form>
		</section>
	{/if}
</div>

<style>
	.source {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		padding: 1rem;
		margin-top: 1rem;
	}

	.source h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.source > p {
		margin: 0;
	}

	.status {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		margin: 0.25rem 0 0.5rem;
	}

	.status p {
		margin: 0;
	}

	.badge {
		align-self: flex-start;
	}

	.state-ok {
		color: var(--mh-ok);
	}

	.state-error {
		color: var(--mh-danger);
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

	.tools {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		margin-top: 0.3rem;
	}

	.facts {
		margin: 0;
	}

	.facts dt {
		font-weight: 600;
	}

	.facts dd {
		margin: 0;
	}

	.mono {
		font-family: 'JetBrains Mono', ui-monospace, monospace;
		font-size: 13px;
		overflow-wrap: anywhere;
	}

	.check {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin: 0.4rem 0 0.75rem;
	}

	.pair {
		display: flex;
		flex-wrap: wrap;
		gap: 0 0.75rem;
	}

	.pair > :global(.field) {
		flex: 1 1 12rem;
	}

	.choice {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 0.5rem 0.9rem 0.25rem;
		margin: 0.25rem 0 0.75rem;
	}

	.choice legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}

	.choice .check {
		margin: 0.25rem 0;
	}
</style>
