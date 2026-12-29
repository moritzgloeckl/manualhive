<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type {
		ApiToken,
		CreatedToken,
		PdfFolderInput,
		PdfFolderStatus,
		PdfFolderTarget,
		PdfFolderView
	} from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, t } from '#lib/i18n/index.ts';

	// Manage › PDF folder (admins): the manuals as files over WebDAV, in a
	// folder on the server and on another WebDAV server.

	type Part = 'receipts' | 'dav' | 'folder' | 'webdav';

	let view = $state<PdfFolderView | null>(null);
	let loadError = $state('');
	let busy = $state<Part | ''>('');
	let message = $state<{ part: Part; kind: 'ok' | 'error'; text: string } | null>(null);

	let davEnabled = $state(false);
	let receipts = $state(false);
	let folder = $state('');
	let url = $state('');
	let username = $state('');
	let password = $state('');

	let tokens = $state<ApiToken[]>([]);
	let tokenName = $state('');
	let tokenNameError = $state('');
	let tokenError = $state('');
	let created = $state<CreatedToken | null>(null);
	let creating = $state(false);
	let copied = $state('');

	function fill(v: PdfFolderView) {
		view = v;
		davEnabled = v.dav_enabled;
		receipts = v.include_receipts;
		folder = v.folder ?? '';
		url = v.remote_url ?? '';
		username = v.remote_username ?? '';
		password = '';
	}

	async function load() {
		loadError = '';
		try {
			const [v, all] = await Promise.all([api().pdfFolder(), api().tokens()]);
			fill(v);
			tokens = all.filter((tk) => tk.scope === 'webdav' && tk.revoked_at === null);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.pdfFolder.error);
		}
	}

	// The status moves on in the background; the forms keep what is typed.
	async function refresh() {
		try {
			view = await api().pdfFolder();
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	onMount(() => {
		void load();
		const timer = setInterval(() => {
			if (view && (view.folder || view.remote_url) && !document.hidden) void refresh();
		}, 3000);
		return () => clearInterval(timer);
	});

	async function save(e: SubmitEvent, part: Part, input: PdfFolderInput) {
		e.preventDefault();
		if (busy) return;
		busy = part;
		message = null;
		try {
			const v = await api().setPdfFolder(input);
			view = v;
			if (part === 'folder') folder = v.folder ?? '';
			if (part === 'webdav') {
				url = v.remote_url ?? '';
				password = '';
			}
			message = { part, kind: 'ok', text: t.pdfFolder.saved };
		} catch (err) {
			if (!handleUnauthorized(err)) message = { part, kind: 'error', text: errorMessage(err) };
		} finally {
			busy = '';
		}
	}

	async function sync(target: PdfFolderTarget, status: PdfFolderStatus) {
		const why = status.needs_confirmation;
		if (why && !(await confirmDestructive(t.pdfFolder.confirmText[why], t.pdfFolder.confirm)))
			return;
		busy = target;
		message = null;
		try {
			view = await api().syncPdfFolder(target, !!why);
		} catch (err) {
			if (!handleUnauthorized(err))
				message = { part: target, kind: 'error', text: errorMessage(err) };
		} finally {
			busy = '';
		}
	}

	async function createToken(e: SubmitEvent) {
		e.preventDefault();
		if (creating) return;
		tokenError = '';
		tokenNameError = '';
		if (!tokenName.trim()) {
			tokenNameError = t.pdfFolder.tokenNameRequired;
			document.getElementById('dav-token-name')?.focus();
			return;
		}
		creating = true;
		try {
			created = await api().createToken(tokenName.trim(), 'webdav');
			const { token: _secret, ...meta } = created;
			void _secret;
			tokens = [...tokens, meta];
			tokenName = '';
		} catch (err) {
			if (!handleUnauthorized(err)) tokenError = errorMessage(err);
		} finally {
			creating = false;
		}
	}

	async function revoke(tk: ApiToken) {
		if (
			!(await confirmDestructive(fmt(t.pdfFolder.revokeConfirm, { name: tk.name }), t.mcp.revoke))
		)
			return;
		tokenError = '';
		try {
			await api().revokeToken(tk.id);
			tokens = tokens.filter((x) => x.id !== tk.id);
			if (created?.id === tk.id) created = null;
		} catch (err) {
			if (!handleUnauthorized(err)) tokenError = errorMessage(err);
		}
	}

	async function copy(id: string, text: string) {
		copied = '';
		try {
			await navigator.clipboard.writeText(text);
			copied = id;
		} catch {
			// The text can still be selected and copied by hand.
			const el = document.getElementById(`copy-${id}`);
			if (el) window.getSelection()?.selectAllChildren(el);
		}
	}

	const day = (ms: number) =>
		new Date(ms).toLocaleDateString(locale, { day: 'numeric', month: 'short', year: 'numeric' });
	const when = (ms: number) =>
		new Date(ms).toLocaleString(locale, { dateStyle: 'medium', timeStyle: 'short' });

	function headline(s: PdfFolderStatus): { text: string; bad: boolean } {
		if (s.running) return { text: t.pdfFolder.running, bad: false };
		if (s.needs_confirmation) return { text: t.pdfFolder.needsYou, bad: true };
		if (s.error) return { text: t.pdfFolder.problem, bad: true };
		if (!s.report) return { text: t.pdfFolder.waiting, bad: false };
		if (s.report.failed + s.report.conflicts + s.report.missing)
			return { text: t.pdfFolder.someProblems, bad: true };
		return { text: t.pdfFolder.upToDate, bad: false };
	}

	function counts(s: PdfFolderStatus): string {
		const r = s.report;
		if (!r) return '';
		const parts = [fmt(t.pdfFolder.files, { count: r.files })];
		if (r.conflicts) parts.push(fmt(t.pdfFolder.conflicts, { count: r.conflicts }));
		if (r.failed) parts.push(fmt(t.pdfFolder.failed, { count: r.failed }));
		if (r.missing) parts.push(fmt(t.pdfFolder.missing, { count: r.missing }));
		return parts.join(' · ');
	}
</script>

<svelte:head><title>{t.pdfFolder.title} · {t.app.name}</title></svelte:head>

{#snippet note(part: Part)}
	{#if message?.part === part}
		<p
			class={message.kind === 'error' ? 'alert' : 'notice'}
			role={message.kind === 'error' ? 'alert' : 'status'}
		>
			{message.text}
		</p>
	{/if}
{/snippet}

{#snippet status(target: PdfFolderTarget, s: PdfFolderStatus)}
	{@const h = headline(s)}
	<div class="status" data-testid="pdf-status-{target}">
		<p class:bad={h.bad}><strong>{h.text}</strong></p>
		{#if s.error}<p>{s.error}</p>{/if}
		{#if s.report}<p class="muted">{counts(s)}</p>{/if}
		{#if s.last_run_at}
			<p class="muted">{fmt(t.pdfFolder.lastRun, { when: when(s.last_run_at) })}</p>
		{/if}
		{#if s.report?.problems.length}
			<ul class="problems">
				{#each s.report.problems as p (p)}<li>{p}</li>{/each}
			</ul>
		{/if}
		<div>
			<button
				type="button"
				class="btn"
				disabled={!!busy || s.running}
				onclick={() => sync(target, s)}
			>
				{s.needs_confirmation ? t.pdfFolder.confirm : t.pdfFolder.sync}
			</button>
		</div>
	</div>
{/snippet}

<div class="container">
	<h1>{t.pdfFolder.title}</h1>
	<p class="muted">{t.pdfFolder.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !view}
		<StateMessage kind="loading" />
	{:else}
		<section class="card block" aria-labelledby="dav-h" data-testid="pdf-dav">
			<h2 id="dav-h">{t.pdfFolder.davTitle}</h2>
			<p class="muted help">{t.pdfFolder.davHelp}</p>
			<form onsubmit={(e) => save(e, 'dav', { dav_enabled: davEnabled })} novalidate>
				<label class="check">
					<input type="checkbox" bind:checked={davEnabled} />
					{t.pdfFolder.davEnable}
				</label>
				{@render note('dav')}
				<div>
					<button type="submit" class="btn btn-primary" disabled={!!busy}>
						{t.pdfFolder.save}
					</button>
				</div>
			</form>
			{#if view.dav_enabled}
				<h3>{t.pdfFolder.davAddress}</h3>
				<div class="copyrow">
					<code id="copy-dav" class="value" data-testid="dav-url">{view.dav_url}</code>
					<button type="button" class="btn" onclick={() => copy('dav', view!.dav_url)}>
						{copied === 'dav' ? t.mcp.copied : t.mcp.copy}
					</button>
				</div>
				<p class="muted help">
					{t.pdfFolder.davLogin}
					{view.dav_url.startsWith('http://') ? t.pdfFolder.davHttps : ''}
				</p>
				<h3>{t.pdfFolder.tokensTitle}</h3>
				{#if tokens.length}
					<ul class="tokens" data-testid="dav-tokens">
						{#each tokens as tk (tk.id)}
							<li>
								<span>
									{fmt(t.mcp.tokenRow, {
										name: tk.name,
										prefix: tk.prefix,
										date: day(tk.created_at)
									})}
									{#if tk.last_used_at}
										<span class="muted">
											· {fmt(t.mcp.lastUsed, { date: day(tk.last_used_at) })}
										</span>
									{/if}
								</span>
								<button
									type="button"
									class="btn btn-danger"
									aria-label="{t.mcp.revoke}: {tk.name}"
									onclick={() => revoke(tk)}
								>
									{t.mcp.revoke}
								</button>
							</li>
						{/each}
					</ul>
				{:else}
					<p class="muted">{t.pdfFolder.noTokens}</p>
				{/if}
				<form onsubmit={createToken} novalidate>
					<TextField
						id="dav-token-name"
						label={t.pdfFolder.tokenName}
						placeholder={t.pdfFolder.tokenNamePlaceholder}
						autocomplete="off"
						error={tokenNameError}
						bind:value={tokenName}
					/>
					<div>
						<button type="submit" class="btn" disabled={creating}>{t.pdfFolder.create}</button>
					</div>
				</form>
				{#if created}
					<div role="status">
						<p><strong>{t.pdfFolder.created}</strong></p>
						<div class="copyrow">
							<code id="copy-token" class="value" data-testid="dav-token">{created.token}</code>
							<button type="button" class="btn" onclick={() => copy('token', created!.token)}>
								{copied === 'token' ? t.mcp.copied : t.mcp.copy}
							</button>
						</div>
					</div>
				{/if}
				{#if tokenError}<p class="alert" role="alert">{tokenError}</p>{/if}
			{/if}
		</section>

		<section class="card block" aria-labelledby="folder-h" data-testid="pdf-folder">
			<h2 id="folder-h">{t.pdfFolder.folderTitle}</h2>
			<p class="muted help">{t.pdfFolder.folderHelp} {t.pdfFolder.ours}</p>
			{#if view.folder}{@render status('folder', view.folder_status)}{/if}
			<form onsubmit={(e) => save(e, 'folder', { folder: folder.trim() })} novalidate>
				<TextField
					id="pdf-folder-path"
					label={t.pdfFolder.folderPath}
					help={t.pdfFolder.folderPathHelp}
					placeholder="/sync"
					autocomplete="off"
					bind:value={folder}
				/>
				{@render note('folder')}
				<div>
					<button type="submit" class="btn btn-primary" disabled={!!busy}>
						{t.pdfFolder.save}
					</button>
				</div>
			</form>
		</section>

		<section class="card block" aria-labelledby="remote-h" data-testid="pdf-webdav">
			<h2 id="remote-h">{t.pdfFolder.remoteTitle}</h2>
			<p class="muted help">{t.pdfFolder.remoteHelp} {t.pdfFolder.ours}</p>
			{#if view.remote_url && !view.remote_allowed}
				<p class="alert" role="status">
					{t.pdfFolder.remoteOff}
					<a href={resolve('/manage/settings')}>{t.manage.settings}</a>
				</p>
			{:else if view.remote_url}
				{@render status('webdav', view.remote_status)}
			{/if}
			<form
				onsubmit={(e) =>
					save(e, 'webdav', {
						remote_url: url.trim(),
						remote_username: username.trim(),
						...(password ? { remote_password: password } : {})
					})}
				novalidate
			>
				<TextField
					id="pdf-remote-url"
					label={t.pdfFolder.remoteUrl}
					help={t.pdfFolder.remoteUrlHelp}
					autocomplete="off"
					bind:value={url}
				/>
				<TextField
					id="pdf-remote-username"
					label={t.pdfFolder.remoteUsername}
					autocomplete="off"
					bind:value={username}
				/>
				<TextField
					id="pdf-remote-password"
					label={t.pdfFolder.remotePassword}
					type="password"
					help={view.remote_password_set
						? t.pdfFolder.remotePasswordSet
						: t.pdfFolder.remotePasswordHelp}
					autocomplete="new-password"
					bind:value={password}
				/>
				{@render note('webdav')}
				<div>
					<button type="submit" class="btn btn-primary" disabled={!!busy}>
						{t.pdfFolder.save}
					</button>
				</div>
			</form>
		</section>

		<form
			class="card block"
			onsubmit={(e) => save(e, 'receipts', { include_receipts: receipts })}
			novalidate
			data-testid="pdf-receipts"
		>
			<label class="check">
				<input type="checkbox" bind:checked={receipts} aria-describedby="receipts-help" />
				<strong>{t.pdfFolder.receipts}</strong>
			</label>
			<p class="muted help" id="receipts-help">{t.pdfFolder.receiptsHelp}</p>
			{@render note('receipts')}
			<div>
				<button type="submit" class="btn btn-primary" disabled={!!busy}>{t.pdfFolder.save}</button>
			</div>
		</form>
	{/if}
</div>

<style>
	.block,
	form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.block {
		padding: 1rem;
		margin: 1rem 0;
	}

	h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	h3 {
		margin: 0.5rem 0 0;
		font-size: var(--mh-body, 14px);
		font-weight: 600;
	}

	.help,
	.status p {
		margin: 0;
	}

	.status {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		overflow-wrap: anywhere;
	}

	.bad {
		color: var(--mh-danger);
	}

	.problems {
		margin: 0;
		padding-left: 1.2rem;
	}

	.copyrow {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}

	.value {
		font-family: var(--mh-mono);
		background: var(--mh-surface-2, var(--mh-surface));
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.4rem 0.6rem;
		overflow-wrap: anywhere;
		max-width: 100%;
	}

	.tokens {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.tokens li {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.4rem 0;
		border-bottom: 1px solid var(--mh-line);
	}
</style>
