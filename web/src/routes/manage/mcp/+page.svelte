<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { ApiToken, CreatedToken, McpView } from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, t } from '#lib/i18n/index.ts';
	import { claudeCodeSnippet, connectorSnippet, homeAssistantSnippet } from '#lib/mcp.ts';

	// Manage › AI assistants (MCP; admins): the switch, the optional
	// home-network mode, the address, `mcp` tokens and client snippets.

	let view = $state<McpView | null>(null);
	let tokens = $state<ApiToken[]>([]);
	let loadError = $state('');
	let enabled = $state(false);
	let lanNoAuth = $state(false);
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');

	let name = $state('');
	let write = $state(false);
	let nameError = $state('');
	let creating = $state(false);
	let created = $state<CreatedToken | null>(null);
	let tokenError = $state('');
	let tokenNotice = $state('');
	let copied = $state('');

	const placeholder = $derived(created?.token ?? t.mcp.tokenPlaceholder);
	const snippets = $derived(
		view
			? [
					{
						id: 'claude-code',
						title: t.mcp.snippetClaudeCode,
						help: t.mcp.snippetClaudeCodeHelp,
						text: claudeCodeSnippet(view.endpoint, placeholder)
					},
					{
						id: 'connector',
						title: t.mcp.snippetDesktop,
						help: t.mcp.snippetDesktopHelp,
						text: connectorSnippet(view.endpoint, placeholder)
					},
					{
						id: 'home-assistant',
						title: t.mcp.snippetHa,
						help: t.mcp.snippetHaHelp,
						text: homeAssistantSnippet(
							view.endpoint,
							view.lan_no_auth && !created ? null : placeholder
						)
					}
				]
			: []
	);

	function show(v: McpView) {
		view = v;
		enabled = v.enabled;
		lanNoAuth = v.lan_no_auth;
	}

	async function load() {
		loadError = '';
		try {
			const [v, all] = await Promise.all([api().mcpSettings(), api().tokens()]);
			show(v);
			tokens = all.filter(
				(tk) => (tk.scope === 'mcp' || tk.scope === 'mcp-write') && tk.revoked_at === null
			);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.mcp.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (busy) return;
		busy = true;
		error = '';
		notice = '';
		try {
			show(await api().setMcpSettings({ enabled, lan_no_auth: lanNoAuth }));
			notice = t.mcp.saved;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function create(e: SubmitEvent) {
		e.preventDefault();
		if (creating) return;
		tokenError = '';
		tokenNotice = '';
		nameError = '';
		if (!name.trim()) {
			nameError = t.mcp.tokenNameRequired;
			document.getElementById('mcp-token-name')?.focus();
			return;
		}
		creating = true;
		try {
			created = await api().createToken(name.trim(), write ? 'mcp-write' : 'mcp');
			const { token: _secret, ...meta } = created;
			void _secret;
			tokens = [...tokens, meta];
			name = '';
			write = false;
		} catch (err) {
			if (!handleUnauthorized(err)) tokenError = errorMessage(err);
		} finally {
			creating = false;
		}
	}

	async function revoke(tk: ApiToken) {
		if (!(await confirmDestructive(fmt(t.mcp.revokeConfirm, { name: tk.name }), t.mcp.revoke)))
			return;
		tokenError = '';
		tokenNotice = '';
		try {
			await api().revokeToken(tk.id);
			tokens = tokens.filter((x) => x.id !== tk.id);
			if (created?.id === tk.id) created = null;
			tokenNotice = t.mcp.revoked;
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

	function day(ms: number): string {
		return new Date(ms).toLocaleDateString(locale, {
			day: 'numeric',
			month: 'short',
			year: 'numeric'
		});
	}
</script>

<svelte:head><title>{t.mcp.title} · {t.app.name}</title></svelte:head>

<div class="container">
	<h1>{t.mcp.title}</h1>
	<p class="muted">{t.mcp.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !view}
		<StateMessage kind="loading" />
	{:else}
		<form class="card block" onsubmit={save} novalidate data-testid="mcp-settings">
			<label class="check">
				<input type="checkbox" bind:checked={enabled} aria-describedby="mcp-enable-help" />
				<strong>{t.mcp.enable}</strong>
			</label>
			<p class="muted help" id="mcp-enable-help">{t.mcp.enableHelp}</p>
			<label class="check">
				<input type="checkbox" bind:checked={lanNoAuth} aria-describedby="mcp-lan-help" />
				<strong>{t.mcp.lan}</strong>
			</label>
			<p class="muted help" id="mcp-lan-help">
				{t.mcp.lanHelp}
				{view.lan_ranges.length
					? fmt(t.mcp.lanRanges, { ranges: view.lan_ranges.join(', ') })
					: t.mcp.lanNoRanges}
			</p>
			{#if lanNoAuth}
				<p class="warning" data-testid="mcp-lan-warning">{t.mcp.lanWarning}</p>
			{/if}
			{#each view.warnings as w (w)}
				<p class="warning">{w}</p>
			{/each}
			{#if view.home_assistant_app}
				<p class="notice" data-testid="mcp-ha-app">
					{view.home_assistant_app.published
						? t.mcp.haAppPublished
						: view.home_assistant_app.discovery
							? t.mcp.haAppPending
							: t.mcp.haAppOff}
				</p>
			{/if}
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice}<p class="notice" role="status">{notice}</p>{/if}
			<div>
				<button type="submit" class="btn btn-primary" disabled={busy}>
					{busy ? t.app.saving : t.mcp.save}
				</button>
			</div>
		</form>

		<section class="card block" aria-labelledby="mcp-endpoint-h">
			<h2 id="mcp-endpoint-h">{t.mcp.endpoint}</h2>
			<p class="muted help">{t.mcp.endpointHelp}</p>
			<div class="copyrow">
				<code id="copy-endpoint" class="value" data-testid="mcp-endpoint">{view.endpoint}</code>
				<button type="button" class="btn" onclick={() => copy('endpoint', view!.endpoint)}>
					{copied === 'endpoint' ? t.mcp.copied : t.mcp.copy}
				</button>
			</div>
		</section>

		<section class="card block" aria-labelledby="mcp-tokens-h">
			<h2 id="mcp-tokens-h">{t.mcp.tokensTitle}</h2>
			<p class="muted help">{t.mcp.tokensIntro}</p>
			{#if tokens.length}
				<ul class="tokens" data-testid="mcp-tokens">
					{#each tokens as tk (tk.id)}
						<li>
							<span>
								{fmt(t.mcp.tokenRow, {
									name: tk.name,
									prefix: tk.prefix,
									date: day(tk.created_at)
								})}
								· {tk.scope === 'mcp-write' ? t.mcp.accessWrite : t.mcp.accessRead}
								{#if tk.last_used_at}
									<span class="muted">· {fmt(t.mcp.lastUsed, { date: day(tk.last_used_at) })}</span>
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
				<p class="muted">{t.mcp.noTokens}</p>
			{/if}
			<form class="create" onsubmit={create} novalidate>
				<TextField
					id="mcp-token-name"
					label={t.mcp.tokenName}
					placeholder={t.mcp.tokenNamePlaceholder}
					autocomplete="off"
					error={nameError}
					bind:value={name}
				/>
				<fieldset class="choice">
					<legend>{t.mcp.access}</legend>
					<label class="check">
						<input type="radio" name="mcp-access" value={false} bind:group={write} />
						{t.mcp.accessRead}
					</label>
					<label class="check">
						<input
							type="radio"
							name="mcp-access"
							value={true}
							bind:group={write}
							aria-describedby="mcp-write-help"
						/>
						{t.mcp.accessWrite}
					</label>
				</fieldset>
				<p class="muted help" id="mcp-write-help">{t.mcp.accessWriteHelp}</p>
				<div>
					<button type="submit" class="btn btn-primary" disabled={creating}>
						{creating ? t.mcp.creating : t.mcp.create}
					</button>
				</div>
			</form>
			{#if created}
				<div class="secret" role="status" data-testid="mcp-token-created">
					<p><strong>{t.mcp.created}</strong></p>
					<div class="copyrow">
						<code id="copy-token" class="value" data-testid="mcp-token-secret">
							{created.token}
						</code>
						<button type="button" class="btn" onclick={() => copy('token', created!.token)}>
							{copied === 'token' ? t.mcp.copied : t.mcp.copy}
						</button>
					</div>
				</div>
			{/if}
			{#if tokenError}<p class="alert" role="alert">{tokenError}</p>{/if}
			{#if tokenNotice}<p class="notice" role="status">{tokenNotice}</p>{/if}
		</section>

		<section class="card block" aria-labelledby="mcp-snippets-h">
			<h2 id="mcp-snippets-h">{t.mcp.snippetsTitle}</h2>
			{#each snippets as s (s.id)}
				<div class="snippet" data-testid="mcp-snippet-{s.id}">
					<h3>{s.title}</h3>
					<p class="muted help">{s.help}</p>
					<pre id="copy-{s.id}">{s.text}</pre>
					<div>
						<button type="button" class="btn" onclick={() => copy(s.id, s.text)}>
							{copied === s.id ? t.mcp.copied : t.mcp.copy}
						</button>
					</div>
				</div>
			{/each}
		</section>
	{/if}
</div>

<style>
	.block {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 1rem;
		margin: 1rem 0;
	}

	.block h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.help {
		margin: 0 0 0.5rem;
	}

	.copyrow {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}

	.value,
	pre {
		font-family: var(--mh-mono);
		background: var(--mh-surface-2, var(--mh-surface));
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.4rem 0.6rem;
		overflow-wrap: anywhere;
		max-width: 100%;
	}

	pre {
		white-space: pre-wrap;
		margin: 0 0 0.4rem;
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

	.create {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
	}

	.choice {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 0.5rem 0.9rem;
		margin: 0.25rem 0;
	}

	.choice legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}

	.secret {
		margin-top: 0.5rem;
	}

	.snippet h3 {
		margin: 0.75rem 0 0.2rem;
		font-size: var(--mh-body, 14px);
		font-weight: 600;
	}
</style>
