<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type {
		ApiToken,
		Coverage,
		CoverageItem,
		CreatedToken,
		Device,
		HomeAssistantSettings,
		HomeAssistantSettingsInput
	} from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, t } from '#lib/i18n/index.ts';
	import { integrationError, type IntegrationProblem } from '#lib/integrations.ts';
	import { session } from '#lib/session.svelte.ts';

	type Message = { kind: 'ok' | 'error'; text: string } | null;

	// Admin: the connection.
	let settings = $state<HomeAssistantSettings | null>(null);
	let settingsError = $state('');
	let url = $state('');
	let token = $state('');
	let removeToken = $state(false);
	let saving = $state(false);
	let saveMessage = $state<Message>(null);

	// Admin: tokens for the Manual Hive integration in Home Assistant
	// (scope `home-assistant`).
	let haTokens = $state<ApiToken[] | null>(null);
	let haTokensError = $state('');
	let haTokenName = $state('');
	let haTokenNameError = $state('');
	let haCreating = $state(false);
	let haCreated = $state<CreatedToken | null>(null);
	let haTokenMessage = $state<Message>(null);
	let haCopied = $state(false);

	// Everyone who can edit: the coverage list.
	let coverage = $state<Coverage | null>(null);
	let problem = $state<IntegrationProblem | null>(null);
	let loading = $state(false);
	let devices = $state<Device[]>([]);
	let busy = $state<Record<string, 'create' | 'link' | 'unlink' | undefined>>({});
	let chosen = $state<Record<string, string>>({});
	type Note = { kind: 'ok' | 'error'; text: string; location?: string | null } | null;
	let notes = $state<Record<string, Note>>({});

	const missing = $derived(coverage ? coverage.devices.filter((d) => !d.has_manual) : []);
	const covered = $derived(coverage ? coverage.devices.filter((d) => d.has_manual) : []);
	// Devices that already stand for an HA device are not offered (the
	// server answers 409 for them unless the link is replaced).
	const linkable = $derived(
		devices
			.filter((d) => !d.ha_device_id)
			.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
	);

	function fill(s: HomeAssistantSettings) {
		settings = s;
		url = s.url ?? '';
		token = '';
		removeToken = false;
	}

	async function loadSettings() {
		settingsError = '';
		try {
			fill(await api().homeAssistantSettings());
		} catch (e) {
			if (handleUnauthorized(e)) return;
			settingsError = errorMessage(e, t.homeAssistant.error);
		}
	}

	async function loadCoverage() {
		if (loading) return;
		loading = true;
		problem = null;
		try {
			const [c, d] = await Promise.all([api().haCoverage(), api().devices()]);
			coverage = c;
			devices = d;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			coverage = null;
			problem = integrationError(e);
		} finally {
			loading = false;
		}
	}

	async function loadHaTokens() {
		haTokensError = '';
		try {
			const all = await api().tokens();
			haTokens = all.filter((tk) => tk.scope === 'home-assistant' && tk.revoked_at === null);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			haTokensError = errorMessage(e, t.homeAssistant.integrationError);
		}
	}

	async function createHaToken(event: SubmitEvent) {
		event.preventDefault();
		if (haCreating) return;
		haTokenMessage = null;
		haTokenNameError = '';
		if (!haTokenName.trim()) {
			haTokenNameError = t.homeAssistant.integrationTokenRequired;
			document.getElementById('ha-integration-token-name')?.focus();
			return;
		}
		haCreating = true;
		try {
			haCreated = await api().createToken(haTokenName.trim(), 'home-assistant');
			const { token: _secret, ...meta } = haCreated;
			void _secret;
			haTokens = [...(haTokens ?? []), meta];
			haTokenName = '';
			haCopied = false;
		} catch (e) {
			if (!handleUnauthorized(e)) haTokenMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			haCreating = false;
		}
	}

	async function revokeHaToken(tk: ApiToken) {
		if (
			!(await confirmDestructive(
				fmt(t.homeAssistant.integrationRevokeConfirm, { name: tk.name }),
				t.mcp.revoke
			))
		)
			return;
		haTokenMessage = null;
		try {
			await api().revokeToken(tk.id);
			haTokens = (haTokens ?? []).filter((x) => x.id !== tk.id);
			if (haCreated?.id === tk.id) haCreated = null;
			haTokenMessage = { kind: 'ok', text: t.homeAssistant.integrationRevoked };
		} catch (e) {
			if (!handleUnauthorized(e)) haTokenMessage = { kind: 'error', text: errorMessage(e) };
		}
	}

	async function copyHaToken() {
		if (!haCreated) return;
		try {
			await navigator.clipboard.writeText(haCreated.token);
			haCopied = true;
		} catch {
			const el = document.getElementById('ha-integration-secret');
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

	onMount(() => {
		if (session.isAdmin) {
			void loadSettings();
			void loadHaTokens();
		}
		void loadCoverage();
	});

	async function save(event: SubmitEvent) {
		event.preventDefault();
		if (saving) return;
		saving = true;
		saveMessage = null;
		const input: HomeAssistantSettingsInput = { url: url.trim() };
		if (token.trim()) input.token = token.trim();
		else if (removeToken) input.token = '';
		try {
			fill(await api().setHomeAssistantSettings(input));
			saveMessage = { kind: 'ok', text: t.homeAssistant.saved };
			void loadCoverage();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			saveMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			saving = false;
		}
	}

	let instanceBusy = $state(false);
	let instanceMessage = $state<Message>(null);

	/** A restored backup next to the original gets its own id. */
	async function newInstanceId() {
		if (instanceBusy) return;
		const ok = await confirmDestructive(
			t.homeAssistant.instanceConfirm,
			t.homeAssistant.instanceNew
		);
		if (!ok) return;
		instanceBusy = true;
		instanceMessage = null;
		try {
			settings = await api().newInstanceId();
			instanceMessage = { kind: 'ok', text: t.homeAssistant.instanceDone };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			instanceMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			instanceBusy = false;
		}
	}

	function label(i: CoverageItem): string {
		if (i.name) return i.name;
		const parts = [i.manufacturer, i.model ?? i.model_id].filter(Boolean).join(' ');
		return parts || t.homeAssistant.unnamed;
	}

	function linkedTo(i: CoverageItem, d: Device) {
		i.device_id = d.id;
		i.device_name = d.name;
		i.matched = 'linked';
		devices = [...devices.filter((x) => x.id !== d.id), d];
	}

	async function create(i: CoverageItem) {
		if (busy[i.id]) return;
		busy[i.id] = 'create';
		notes[i.id] = null;
		try {
			const r = await api().haCreateDevice(i.id);
			linkedTo(i, r.device);
			notes[i.id] = {
				kind: 'ok',
				text: fmt(t.homeAssistant.createdNotice, { name: r.device.name }),
				location: r.location_created
			};
		} catch (e) {
			if (handleUnauthorized(e)) return;
			notes[i.id] = { kind: 'error', text: errorMessage(e) };
		} finally {
			busy[i.id] = undefined;
		}
	}

	async function link(event: SubmitEvent, i: CoverageItem) {
		event.preventDefault();
		const id = Number(chosen[i.id]);
		if (busy[i.id] || !id) return;
		busy[i.id] = 'link';
		notes[i.id] = null;
		try {
			const d = await api().haLinkDevice(i.id, id);
			linkedTo(i, d);
			notes[i.id] = { kind: 'ok', text: fmt(t.homeAssistant.linkedNotice, { name: d.name }) };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			notes[i.id] = { kind: 'error', text: errorMessage(e) };
		} finally {
			busy[i.id] = undefined;
		}
	}

	async function unlink(i: CoverageItem) {
		if (busy[i.id] || i.device_id === null) return;
		busy[i.id] = 'unlink';
		notes[i.id] = null;
		try {
			const d = await api().haUnlinkDevice(i.device_id);
			devices = [...devices.filter((x) => x.id !== d.id), d];
			i.device_id = null;
			i.device_name = null;
			i.matched = null;
			notes[i.id] = { kind: 'ok', text: t.homeAssistant.unlinkedNotice };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			notes[i.id] = { kind: 'error', text: errorMessage(e) };
		} finally {
			busy[i.id] = undefined;
		}
	}
</script>

{#snippet item(i: CoverageItem)}
	{@const name = label(i)}
	<li class="item" data-testid="ha-device">
		<div class="head">
			<span class="title">{name}</span>
			{#if i.has_manual}
				<span class="tag ok-tag">{fmt(t.homeAssistant.manuals, { count: i.manuals })}</span>
			{:else}
				<span class="tag miss-tag">{t.homeAssistant.noManual}</span>
			{/if}
		</div>
		<p class="meta small">
			{#if i.manufacturer || i.model || i.model_id}
				<span>{[i.manufacturer, i.model, i.model_id].filter(Boolean).join(' · ')}</span>
			{/if}
			{#if i.area}<span>{fmt(t.homeAssistant.area, { area: i.area })}</span>{/if}
			<span data-testid="ha-match">
				{#if i.device_id !== null}
					{i.matched === 'model' ? t.homeAssistant.matchedBy : t.homeAssistant.linked}:
					<a href={resolve('/device/[id]', { id: String(i.device_id) })}>{i.device_name}</a>
				{:else}
					{t.homeAssistant.noDevice}
				{/if}
			</span>
		</p>
		{#if i.device_id === null}
			<div class="actions">
				<button
					type="button"
					class="btn btn-primary small"
					disabled={!!busy[i.id]}
					onclick={() => create(i)}
					data-testid="ha-create"
				>
					{busy[i.id] === 'create' ? t.homeAssistant.creating : t.homeAssistant.create}
				</button>
				{#if linkable.length}
					<details class="link">
						<summary>{t.homeAssistant.linkTo}</summary>
						<form class="link-form" onsubmit={(e) => link(e, i)}>
							<label class="visually-hidden" for="ha-link-{i.id}">
								{fmt(t.homeAssistant.linkLabel, { name })}
							</label>
							<select id="ha-link-{i.id}" bind:value={chosen[i.id]} data-testid="ha-link-select">
								<option value="">{t.homeAssistant.chooseDevice}</option>
								{#each linkable as d (d.id)}
									<option value={String(d.id)}>{d.name}</option>
								{/each}
							</select>
							<button
								type="submit"
								class="btn small"
								disabled={!!busy[i.id] || !chosen[i.id]}
								data-testid="ha-link"
							>
								{busy[i.id] === 'link' ? t.homeAssistant.linking : t.homeAssistant.link}
							</button>
						</form>
					</details>
				{/if}
			</div>
		{:else if i.matched === 'linked'}
			<div class="actions">
				<button
					type="button"
					class="btn btn-ghost small"
					disabled={!!busy[i.id]}
					onclick={() => unlink(i)}
				>
					{t.homeAssistant.unlink}
				</button>
			</div>
		{/if}
		{#if notes[i.id]}
			{@const n = notes[i.id]!}
			<p
				class={n.kind === 'error' ? 'bad small' : 'ok small'}
				role={n.kind === 'error' ? 'alert' : 'status'}
				data-testid="ha-note"
			>
				{n.text}
				{#if n.location}{fmt(t.homeAssistant.createdLocation, { name: n.location })}{/if}
			</p>
		{/if}
	</li>
{/snippet}

<svelte:head><title>{t.homeAssistant.title} · {t.app.name}</title></svelte:head>

<div class="container">
	<h1>{t.homeAssistant.title}</h1>
	<p class="muted">{t.homeAssistant.intro}</p>

	{#if session.isAdmin}
		{#if settingsError}
			<StateMessage kind="error" message={settingsError} onretry={loadSettings} />
		{:else if settings}
			<form class="card block" onsubmit={save} novalidate data-testid="ha-settings">
				<h2>{t.homeAssistant.settingsTitle}</h2>
				<TextField
					id="ha-url"
					type="url"
					label={t.homeAssistant.address}
					help={t.homeAssistant.addressHelp}
					autocomplete="off"
					bind:value={url}
				/>
				<TextField
					id="ha-token"
					type="password"
					autocomplete="off"
					label={t.homeAssistant.token}
					help={settings.token_set
						? `${t.homeAssistant.tokenSet} ${t.homeAssistant.tokenHelp}`
						: t.homeAssistant.tokenHelp}
					bind:value={token}
				/>
				{#if settings.token_set}
					<label class="check">
						<input type="checkbox" bind:checked={removeToken} />
						{t.homeAssistant.removeToken}
					</label>
				{/if}
				{#if saveMessage}
					<p
						class={saveMessage.kind === 'error' ? 'bad' : 'ok'}
						role={saveMessage.kind === 'error' ? 'alert' : 'status'}
						data-testid="ha-save-message"
					>
						{saveMessage.text}
					</p>
				{/if}
				<div>
					<button type="submit" class="btn btn-primary" disabled={saving}>
						{saving ? t.app.saving : t.homeAssistant.save}
					</button>
				</div>
			</form>
		{/if}
		{#if settings}
			<section class="card block" aria-labelledby="ha-instance-h" data-testid="ha-instance">
				<h2 id="ha-instance-h">{t.homeAssistant.instanceTitle}</h2>
				<p class="muted">{t.homeAssistant.instanceHelp}</p>
				<p><code data-testid="ha-instance-id">{settings.instance_id}</code></p>
				{#if instanceMessage}
					<p
						class={instanceMessage.kind === 'error' ? 'bad' : 'ok'}
						role={instanceMessage.kind === 'error' ? 'alert' : 'status'}
					>
						{instanceMessage.text}
					</p>
				{/if}
				<div>
					<button type="button" class="btn" disabled={instanceBusy} onclick={newInstanceId}>
						{t.homeAssistant.instanceNew}
					</button>
				</div>
			</section>
		{/if}

		<section class="card block" aria-labelledby="ha-integration-h" data-testid="ha-integration">
			<h2 id="ha-integration-h">{t.homeAssistant.integrationTitle}</h2>
			<p class="muted">{t.homeAssistant.integrationIntro}</p>
			<p class="muted">{t.homeAssistant.integrationHelp}</p>
			<h3>{t.homeAssistant.integrationTokens}</h3>
			{#if haTokensError}
				<StateMessage kind="error" message={haTokensError} onretry={loadHaTokens} />
			{:else if !haTokens}
				<StateMessage kind="loading" />
			{:else if haTokens.length}
				<ul class="tokens" data-testid="ha-integration-tokens">
					{#each haTokens as tk (tk.id)}
						<li>
							<span>
								{fmt(t.mcp.tokenRow, {
									name: tk.name,
									prefix: tk.prefix,
									date: day(tk.created_at)
								})}
								{#if tk.last_used_at}
									<span class="muted">· {fmt(t.mcp.lastUsed, { date: day(tk.last_used_at) })}</span>
								{/if}
							</span>
							<button
								type="button"
								class="btn btn-danger"
								aria-label="{t.mcp.revoke}: {tk.name}"
								onclick={() => revokeHaToken(tk)}
							>
								{t.mcp.revoke}
							</button>
						</li>
					{/each}
				</ul>
			{:else}
				<p class="muted">{t.homeAssistant.integrationNoTokens}</p>
			{/if}
			<form class="create" onsubmit={createHaToken} novalidate>
				<TextField
					id="ha-integration-token-name"
					label={t.homeAssistant.integrationTokenName}
					placeholder={t.homeAssistant.integrationTokenPlaceholder}
					autocomplete="off"
					error={haTokenNameError}
					bind:value={haTokenName}
				/>
				<div>
					<button type="submit" class="btn btn-primary" disabled={haCreating}>
						{haCreating ? t.homeAssistant.integrationCreating : t.homeAssistant.integrationCreate}
					</button>
				</div>
			</form>
			{#if haCreated}
				<div class="secret" role="status" data-testid="ha-integration-created">
					<p><strong>{t.homeAssistant.integrationCreated}</strong></p>
					<div class="copyrow">
						<code id="ha-integration-secret" class="value" data-testid="ha-integration-secret">
							{haCreated.token}
						</code>
						<button type="button" class="btn" onclick={copyHaToken}>
							{haCopied ? t.mcp.copied : t.mcp.copy}
						</button>
					</div>
				</div>
			{/if}
			{#if haTokenMessage}
				<p
					class={haTokenMessage.kind === 'error' ? 'bad' : 'ok'}
					role={haTokenMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{haTokenMessage.text}
				</p>
			{/if}
		</section>
	{/if}

	<section class="section" aria-labelledby="coverage-h">
		<div class="section-head">
			<h2 id="coverage-h">{t.homeAssistant.coverageTitle}</h2>
			<button
				type="button"
				class="btn btn-ghost small"
				disabled={loading}
				onclick={loadCoverage}
				data-testid="ha-refresh"
			>
				{t.homeAssistant.refresh}
			</button>
		</div>

		{#if loading && !coverage}
			<StateMessage kind="loading" message={t.homeAssistant.loadingDevices} />
		{:else if problem?.blocked === 'off'}
			<p class="notice" role="status" data-testid="ha-off">
				{t.homeAssistant.off}
				{#if session.isAdmin}<a href={resolve('/manage/settings')}>
						{t.homeAssistant.openSettings}
					</a>{/if}
			</p>
		{:else if problem?.blocked === 'unset'}
			<p class="notice" role="status" data-testid="ha-unset">{t.homeAssistant.notConfigured}</p>
		{:else if problem}
			<StateMessage kind="error" message={problem.message} onretry={loadCoverage} />
		{:else if coverage}
			{#if coverage.devices.length === 0}
				<StateMessage kind="empty" title={t.homeAssistant.empty} />
			{:else}
				<p class="summary" data-testid="ha-summary">
					<strong>
						{coverage.without_manual
							? fmt(t.homeAssistant.summary, {
									count: coverage.without_manual,
									total: coverage.total
								})
							: t.homeAssistant.allCovered}
					</strong>
				</p>
				<p class="muted small">
					{#if coverage.ha_version}{fmt(t.homeAssistant.version, {
							version: coverage.ha_version
						})}{/if}
					{#if coverage.ignored}
						{coverage.ha_version ? '·' : ''}
						{fmt(t.homeAssistant.ignored, { count: coverage.ignored })}{/if}
				</p>
				{#if missing.length}
					<ul class="list" data-testid="ha-missing">
						{#each missing as i (i.id)}{@render item(i)}{/each}
					</ul>
				{/if}
				{#if covered.length}
					<ul class="list covered" data-testid="ha-covered">
						{#each covered as i (i.id)}{@render item(i)}{/each}
					</ul>
				{/if}
			{/if}
		{/if}
	</section>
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

	.block h3 {
		margin: 0.5rem 0 0;
		font-size: var(--mh-body, 14px);
		font-weight: 600;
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

	.secret {
		margin-top: 0.5rem;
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

	.section-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}

	.summary {
		margin: 0.5rem 0 0.25rem;
	}

	.list {
		list-style: none;
		margin: 0.75rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.item {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.85rem 1rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
		min-width: 0;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.25rem 0.75rem;
	}

	.title {
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.tag {
		font-size: 0.8125rem;
		font-weight: 600;
		padding: 0.05rem 0.5rem;
		border-radius: 999px;
	}

	.miss-tag {
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.ok-tag {
		color: var(--mh-ok);
	}

	.meta {
		margin: 0;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
		color: var(--mh-muted);
		overflow-wrap: anywhere;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-start;
		gap: 0.5rem 0.75rem;
	}

	.link summary {
		cursor: pointer;
		min-height: 44px;
		display: flex;
		align-items: center;
		color: var(--mh-honey-deep);
	}

	.link-form {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin-top: 0.25rem;
	}

	.link-form select {
		min-width: 0;
		max-width: 100%;
		min-height: 44px;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
