<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type {
		AiProvider,
		AiProviderKind,
		AiQueue,
		AiRole,
		AiSettings,
		AiTestResult,
		AiUsage
	} from '#lib/api/types.ts';
	import { KINDS, count, defaultAddress, isDefaultAddress, testLines } from '#lib/ai.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import AiSetupWizard from '#lib/components/AiSetupWizard.svelte';
	import { ApiError } from '#lib/api/client.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	type Message = { kind: 'ok' | 'error'; text: string } | null;
	const ROLES: AiRole[] = ['chat', 'vision', 'embedding'];

	let loadError = $state('');
	let settings = $state<AiSettings | null>(null);
	let queue = $state<AiQueue | null>(null);
	let usage = $state<AiUsage | null>(null);

	// Switches and budget.
	let enabled = $state(false);
	let features = $state<Record<string, boolean>>({});
	let dailyRequests = $state('');
	let dailyTokens = $state('');
	let concurrency = $state('');
	let askCap = $state('');
	let askParallel = $state('');
	let monthlyRequests = $state('');
	let monthlyTokens = $state('');
	let askPerMinute = $state('');
	let retentionDays = $state('');
	let sBusy = $state(false);
	let sMessage = $state<Message>(null);

	// Provider form (add or edit).
	let editing = $state<AiProvider | null>(null);
	let formOpen = $state(false);
	let pKind = $state<AiProviderKind>('ollama');
	let pName = $state('');
	let pUrl = $state('');
	let pKey = $state('');
	let pRemoveKey = $state(false);
	let pEffort = $state('');
	let pStructured = $state(true);
	let pInsecure = $state(false);
	let pAllowInsecure = $state(false);
	let pBusy = $state(false);
	let pMessage = $state<Message>(null);

	// Connection tests, per provider.
	let testModel = $state<Record<number, string>>({});
	let testing = $state<number | null>(null);
	let tests = $state<Record<number, { ok: boolean; lines: string[] }>>({});

	// Models per role.
	let roleProvider = $state<Record<AiRole, string>>({ chat: '', vision: '', embedding: '' });
	let roleModel = $state<Record<AiRole, string>>({ chat: '', vision: '', embedding: '' });
	let roleErrors = $state<Record<AiRole, string>>({ chat: '', vision: '', embedding: '' });
	let rerankProvider = $state('');
	let rerankModel = $state('');
	let rerankError = $state('');
	let visionPx = $state('');
	let visionPxError = $state('');
	let rBusy = $state(false);
	let rMessage = $state<Message>(null);

	// Delete all AI data.
	let deletePhrase = $state('');
	let dBusy = $state(false);
	let dMessage = $state<Message>(null);

	// Queue.
	let qBusy = $state(false);
	let qMessage = $state<Message>(null);

	function fill(s: AiSettings) {
		settings = s;
		enabled = s.enabled;
		features = { ...s.features };
		dailyRequests = String(s.budget.daily_requests);
		dailyTokens = String(s.budget.daily_tokens);
		concurrency = String(s.budget.concurrency);
		askCap = String(s.ask_daily_cap);
		askParallel = String(s.ask_concurrency);
		monthlyRequests = String(s.budget.monthly_requests);
		monthlyTokens = String(s.budget.monthly_tokens);
		askPerMinute = String(s.ask_per_minute);
		retentionDays = String(s.retention_days);
		for (const p of s.providers) testModel[p.id] ??= '';
		for (const role of ROLES) {
			const r = s.roles[role];
			roleProvider[role] = r ? String(r.provider_id) : '';
			roleModel[role] = r?.model ?? '';
			roleErrors[role] = '';
		}
		rerankProvider = s.reranker ? String(s.reranker.provider_id) : '';
		rerankModel = s.reranker?.model ?? '';
		rerankError = '';
		visionPx = String(s.vision_max_px);
		visionPxError = '';
	}

	async function refreshStatus() {
		const [q, u] = await Promise.all([api().aiQueue(), api().aiUsage()]);
		queue = q;
		usage = u;
	}

	async function load() {
		loadError = '';
		try {
			const [s] = await Promise.all([api().aiSettings(), refreshStatus()]);
			fill(s);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.ai.error);
		}
	}

	onMount(load);

	async function wizardSaved(s: AiSettings) {
		fill(s);
		await refreshStatus();
	}

	const featureLabel = (k: string) => (t.ai.features as Record<string, string>)[k] ?? k;
	const featureHelp = (k: string) => (t.ai.featureHelp as Record<string, string>)[k] ?? '';
	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

	async function saveSettings(event: SubmitEvent) {
		event.preventDefault();
		if (sBusy || !settings) return;
		const req = count(dailyRequests);
		const tok = count(dailyTokens);
		const conc = count(concurrency);
		const cap = count(askCap);
		const par = count(askParallel);
		const mReq = count(monthlyRequests);
		const mTok = count(monthlyTokens);
		const perMin = count(askPerMinute);
		const keep = count(retentionDays);
		const d = settings.defaults;
		if (
			mReq == null ||
			mTok == null ||
			perMin == null ||
			perMin > d.max_ask_per_minute ||
			keep == null ||
			keep < d.min_retention_days ||
			keep > d.max_retention_days
		) {
			sMessage = { kind: 'error', text: t.errors.generic };
			return;
		}
		if (
			req == null ||
			tok == null ||
			conc == null ||
			conc < 1 ||
			cap == null ||
			cap > settings.defaults.max_ask_daily_cap ||
			par == null ||
			par < 1 ||
			par > settings.defaults.max_ask_concurrency
		) {
			sMessage = { kind: 'error', text: t.errors.generic };
			return;
		}
		sBusy = true;
		sMessage = null;
		try {
			fill(
				await api().setAiSettings({
					enabled,
					features,
					budget: {
						daily_requests: req,
						daily_tokens: tok,
						concurrency: conc,
						monthly_requests: mReq,
						monthly_tokens: mTok
					},
					ask_daily_cap: cap,
					ask_concurrency: par,
					ask_per_minute: perMin,
					retention_days: keep
				})
			);
			await refreshStatus();
			sMessage = { kind: 'ok', text: t.ai.saved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			sMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			sBusy = false;
		}
	}

	async function deleteAll(event: SubmitEvent) {
		event.preventDefault();
		if (dBusy || !settings) return;
		if (deletePhrase.trim() !== settings.defaults.delete_phrase) {
			dMessage = { kind: 'error', text: t.ai.deletePhraseWrong };
			return;
		}
		dBusy = true;
		dMessage = null;
		try {
			const r = await api().aiDeleteAll(deletePhrase.trim());
			const rows =
				Object.values(r.tables).reduce((a, b) => a + b, 0) + r.outbound + r.cheat_sheet_edits;
			deletePhrase = '';
			fill(await api().aiSettings());
			await refreshStatus();
			dMessage = {
				kind: 'ok',
				text: fmt(r.ai_enabled ? t.ai.deletedStillOn : t.ai.deleted, {
					rows: rows.toLocaleString()
				})
			};
		} catch (e) {
			if (handleUnauthorized(e)) return;
			dMessage = {
				kind: 'error',
				text:
					e instanceof ApiError && e.code === 'still_stopping'
						? t.ai.deleteStillStopping
						: errorMessage(e)
			};
		} finally {
			dBusy = false;
		}
	}

	function openAdd() {
		if (!settings) return;
		editing = null;
		pKind = 'ollama';
		pName = '';
		pUrl = defaultAddress('ollama', settings.defaults);
		pKey = '';
		pRemoveKey = false;
		pEffort = '';
		pStructured = true;
		pInsecure = false;
		pAllowInsecure = false;
		pMessage = null;
		formOpen = true;
	}

	function openEdit(p: AiProvider) {
		editing = p;
		pKind = p.kind;
		pName = p.name;
		pUrl = p.base_url;
		pKey = '';
		pRemoveKey = false;
		pEffort = p.options.effort ?? '';
		pStructured = p.options.structured_output;
		pInsecure = false;
		pAllowInsecure = false;
		pMessage = null;
		formOpen = true;
	}

	function kindChanged() {
		if (settings && !editing && isDefaultAddress(pUrl, settings.defaults)) {
			pUrl = defaultAddress(pKind, settings.defaults);
		}
	}

	async function saveProvider(event: SubmitEvent) {
		event.preventDefault();
		if (pBusy || !settings) return;
		pBusy = true;
		pMessage = null;
		try {
			if (editing) {
				const key = pKey.trim() ? pKey.trim() : pRemoveKey ? '' : undefined;
				await api().updateAiProvider(editing.id, {
					name: pName.trim() || undefined,
					base_url: pUrl.trim(),
					api_key: key,
					effort: pKind === 'anthropic' ? pEffort : undefined,
					structured_output: pStructured,
					allow_insecure_http: pAllowInsecure || undefined
				});
			} else {
				await api().createAiProvider({
					kind: pKind,
					name: pName.trim() || undefined,
					base_url: pUrl.trim(),
					api_key: pKey.trim() || undefined,
					effort: pKind === 'anthropic' && pEffort ? pEffort : undefined,
					structured_output: pStructured,
					allow_insecure_http: pAllowInsecure || undefined
				});
			}
			fill(await api().aiSettings());
			formOpen = false;
			editing = null;
			pMessage = { kind: 'ok', text: t.ai.providerSaved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.code === 'insecure_key') pInsecure = true;
			pMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			pBusy = false;
		}
	}

	async function removeProvider(p: AiProvider) {
		if (!(await confirmDestructive(fmt(t.ai.removeConfirm, { name: p.name }), t.ai.remove))) {
			return;
		}
		try {
			await api().deleteAiProvider(p.id);
			fill(await api().aiSettings());
		} catch (e) {
			if (handleUnauthorized(e)) return;
			pMessage = { kind: 'error', text: errorMessage(e) };
		}
	}

	async function testProvider(p: AiProvider) {
		if (testing != null) return;
		testing = p.id;
		try {
			const r: AiTestResult = await api().testAiProvider(p.id, testModel[p.id]?.trim());
			tests[p.id] = testLines(r);
			await refreshStatus();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			tests[p.id] = { ok: false, lines: [errorMessage(e)] };
		} finally {
			testing = null;
		}
	}

	async function saveRoles(event: SubmitEvent) {
		event.preventDefault();
		if (rBusy) return;
		let bad = false;
		for (const role of ROLES) {
			roleErrors[role] = roleProvider[role] && !roleModel[role].trim() ? t.ai.modelRequired : '';
			bad ||= roleErrors[role] !== '';
		}
		rerankError = rerankProvider && !rerankModel.trim() ? t.ai.modelRequired : '';
		const px = Number(visionPx);
		const pxMin = settings?.defaults.vision_min_px ?? 256;
		const pxMax = settings?.defaults.vision_max_px ?? 4096;
		visionPxError =
			Number.isInteger(px) && px >= pxMin && px <= pxMax
				? ''
				: fmt(t.ai.visionPxRange, { min: pxMin, max: pxMax });
		if (bad || rerankError || visionPxError) return;
		rBusy = true;
		rMessage = null;
		const roles: Partial<Record<AiRole, { provider_id: number; model: string } | null>> = {};
		for (const role of ROLES) {
			roles[role] = roleProvider[role]
				? { provider_id: Number(roleProvider[role]), model: roleModel[role].trim() }
				: null;
		}
		try {
			const reranker = rerankProvider
				? { provider_id: Number(rerankProvider), model: rerankModel.trim() }
				: null;
			fill(await api().setAiSettings({ roles, reranker, vision_max_px: px }));
			rMessage = { kind: 'ok', text: t.ai.rolesSaved };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			rMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			rBusy = false;
		}
	}

	function roleProviderChanged(role: AiRole) {
		const p = settings?.providers.find((x) => String(x.id) === roleProvider[role]);
		if (p?.kind === 'anthropic' && !roleModel[role].trim() && settings) {
			roleModel[role] = settings.defaults.anthropic_model;
		}
	}

	async function queueAction(action: 'pause' | 'resume' | 'test' | 'refresh') {
		if (qBusy) return;
		qBusy = true;
		qMessage = null;
		try {
			if (action === 'pause') queue = await api().pauseAiQueue();
			else if (action === 'resume') queue = await api().resumeAiQueue();
			else if (action === 'test') {
				await api().aiTestJob();
				qMessage = { kind: 'ok', text: t.ai.testJobQueued };
			}
			await refreshStatus();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			qMessage = { kind: 'error', text: errorMessage(e) };
		} finally {
			qBusy = false;
		}
	}

	const queueState = $derived(
		!queue
			? ''
			: !queue.enabled
				? t.ai.queueOff
				: queue.paused
					? t.ai.queuePaused
					: queue.counts.running > 0
						? t.ai.queueRunning
						: t.ai.queueIdle
	);
</script>

<svelte:head><title>{t.ai.title} · {t.app.name}</title></svelte:head>

<div class="container">
	<h1>{t.ai.title}</h1>
	<p class="muted">{t.ai.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !settings || !queue || !usage}
		<StateMessage kind="loading" />
	{:else}
		<AiSetupWizard {settings} onchanged={fill} onsaved={wizardSaved} />

		<form class="card block" onsubmit={saveSettings} novalidate data-testid="ai-settings">
			<h2>{t.ai.switchTitle}</h2>
			<label class="check">
				<input type="checkbox" bind:checked={enabled} data-testid="ai-enabled" />
				<span>
					<strong>{t.ai.enabled}</strong><br />
					<span class="muted small">{t.ai.enabledHelp}</span>
				</span>
			</label>
			<fieldset>
				<legend>{t.ai.featuresTitle}</legend>
				<p class="muted small">{t.ai.featuresHelp}</p>
				<ul class="plain">
					{#each Object.keys(features) as k (k)}
						<li>
							<label class="check">
								<input type="checkbox" bind:checked={features[k]} data-testid={`ai-feature-${k}`} />
								<span>
									{featureLabel(k)}<br />
									<span class="muted small">{featureHelp(k)}</span>
								</span>
							</label>
						</li>
					{/each}
				</ul>
				<p class="muted small">{t.ai.comingLater}</p>
			</fieldset>
			<fieldset>
				<legend>{t.ai.budgetTitle}</legend>
				<div class="grid">
					<TextField
						id="ai-daily-requests"
						type="number"
						min="0"
						inputmode="numeric"
						label={t.ai.dailyRequests}
						help={t.ai.dailyRequestsHelp}
						bind:value={dailyRequests}
					/>
					<TextField
						id="ai-daily-tokens"
						type="number"
						min="0"
						inputmode="numeric"
						label={t.ai.dailyTokens}
						help={t.ai.dailyTokensHelp}
						bind:value={dailyTokens}
					/>
					<TextField
						id="ai-concurrency"
						type="number"
						min="1"
						max={settings.defaults.max_concurrency}
						inputmode="numeric"
						label={t.ai.concurrency}
						help={fmt(t.ai.concurrencyHelp, { max: settings.defaults.max_concurrency })}
						bind:value={concurrency}
					/>
					<TextField
						id="ai-monthly-requests"
						type="number"
						min="0"
						inputmode="numeric"
						label={t.ai.monthlyRequests}
						help={t.ai.monthlyRequestsHelp}
						bind:value={monthlyRequests}
					/>
					<TextField
						id="ai-monthly-tokens"
						type="number"
						min="0"
						inputmode="numeric"
						label={t.ai.monthlyTokens}
						help={t.ai.monthlyTokensHelp}
						bind:value={monthlyTokens}
					/>
					<TextField
						id="ai-retention-days"
						type="number"
						min={String(settings.defaults.min_retention_days)}
						max={settings.defaults.max_retention_days}
						inputmode="numeric"
						label={t.ai.retentionDays}
						help={fmt(t.ai.retentionDaysHelp, {
							min: settings.defaults.min_retention_days,
							max: settings.defaults.max_retention_days
						})}
						bind:value={retentionDays}
					/>
				</div>
			</fieldset>
			<fieldset data-testid="ai-ask-limits">
				<legend>{t.ai.askTitle}</legend>
				<div class="grid">
					<TextField
						id="ai-ask-cap"
						type="number"
						min="0"
						max={settings.defaults.max_ask_daily_cap}
						inputmode="numeric"
						label={t.ai.askDailyCap}
						help={t.ai.askDailyCapHelp}
						bind:value={askCap}
					/>
					<TextField
						id="ai-ask-parallel"
						type="number"
						min="1"
						max={settings.defaults.max_ask_concurrency}
						inputmode="numeric"
						label={t.ai.askConcurrency}
						help={fmt(t.ai.askConcurrencyHelp, { max: settings.defaults.max_ask_concurrency })}
						bind:value={askParallel}
					/>
					<TextField
						id="ai-ask-per-minute"
						type="number"
						min="0"
						max={settings.defaults.max_ask_per_minute}
						inputmode="numeric"
						label={t.ai.askPerMinute}
						help={fmt(t.ai.askPerMinuteHelp, { max: settings.defaults.max_ask_per_minute })}
						bind:value={askPerMinute}
					/>
				</div>
				<p class="muted small">{fmt(t.ai.askToday, { count: settings.ask_answers_today })}</p>
				<p class="muted small" data-testid="ai-ask-logged">
					{fmt(t.ai.askLogged, { rows: settings.ask_log_rows.toLocaleString() })}
				</p>
			</fieldset>
			{#if sMessage}
				<p
					class={sMessage.kind === 'error' ? 'bad' : 'ok'}
					role={sMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{sMessage.text}
				</p>
			{/if}
			<div>
				<button type="submit" class="btn btn-primary" disabled={sBusy}>
					{sBusy ? t.app.saving : t.ai.save}
				</button>
			</div>
		</form>

		<section class="card block" aria-labelledby="ai-providers-h" data-testid="ai-providers">
			<h2 id="ai-providers-h">{t.ai.providersTitle}</h2>
			<p class="muted small">{t.ai.providersHelp}</p>
			{#if settings.providers.length === 0}
				<p class="muted">{t.ai.noProviders}</p>
			{:else}
				<ul class="plain providers">
					{#each settings.providers as p (p.id)}
						<li class="provider" data-testid={`ai-provider-${p.id}`}>
							<div class="head">
								<strong>{p.name}</strong>
								<span class="muted">{t.ai.kinds[p.kind]}</span>
								{#if p.leaves_home_network}
									<span class="badge cloud" title={t.ai.leavesHomeHelp}>{t.ai.leavesHome}</span>
								{:else}
									<span class="badge">{t.ai.staysHome}</span>
								{/if}
								{#if p.key_set}<span class="badge">{t.ai.keyStored}</span>{/if}
							</div>
							<p class="addr muted small">{p.base_url}</p>
							{#if p.leaves_home_network}
								<p class="muted small">{t.ai.leavesHomeHelp}</p>
							{/if}
							{#if p.key_blocked}
								<p class="bad small" role="status" data-testid={`ai-provider-${p.id}-blocked`}>
									{t.ai.keyBlocked}
								</p>
							{/if}
							<div class="test">
								<TextField
									id={`ai-test-model-${p.id}`}
									label={t.ai.testModel}
									help={t.ai.testModelHelp}
									autocomplete="off"
									bind:value={testModel[p.id]}
								/>
							</div>
							<div class="actions">
								<button
									type="button"
									class="btn"
									aria-label={fmt(t.ai.testLabel, { name: p.name })}
									disabled={testing != null}
									onclick={() => testProvider(p)}
								>
									{testing === p.id ? t.ai.testing : t.ai.test}
								</button>
								<button
									type="button"
									class="btn btn-ghost"
									aria-label={fmt(t.ai.editLabel, { name: p.name })}
									onclick={() => openEdit(p)}
								>
									{t.ai.edit}
								</button>
								<button
									type="button"
									class="btn btn-ghost danger"
									aria-label={fmt(t.ai.removeLabel, { name: p.name })}
									onclick={() => removeProvider(p)}
								>
									{t.ai.remove}
								</button>
							</div>
							{#if !enabled && !settings.enabled}
								<p class="muted small">{t.ai.testNeedsAi}</p>
							{/if}
							{#if tests[p.id]}
								<div
									class="result {tests[p.id].ok ? 'ok' : 'bad'}"
									role={tests[p.id].ok ? 'status' : 'alert'}
									data-testid={`ai-test-result-${p.id}`}
								>
									{#each tests[p.id].lines as line, i (i)}
										<p>{line}</p>
									{/each}
								</div>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}

			{#if pMessage && !formOpen}
				<p
					class={pMessage.kind === 'error' ? 'bad' : 'ok'}
					role={pMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{pMessage.text}
				</p>
			{/if}

			{#if formOpen}
				<form class="sub" onsubmit={saveProvider} novalidate data-testid="ai-provider-form">
					<h3>{editing ? fmt(t.ai.editTitle, { name: editing.name }) : t.ai.addTitle}</h3>
					<div class="field">
						<label for="ai-kind">{t.ai.kind}</label>
						<select
							id="ai-kind"
							bind:value={pKind}
							onchange={kindChanged}
							disabled={editing != null}
							aria-describedby="ai-kind-help"
						>
							{#each KINDS as k (k)}
								<option value={k}>{t.ai.kinds[k]}</option>
							{/each}
						</select>
						<span class="help" id="ai-kind-help">{t.ai.kindHelp[pKind]}</span>
					</div>
					<TextField id="ai-name" label={t.ai.name} autocomplete="off" bind:value={pName} />
					<TextField
						id="ai-url"
						type="url"
						label={t.ai.address}
						help={t.ai.addressHelp}
						autocomplete="off"
						bind:value={pUrl}
					/>
					<TextField
						id="ai-key"
						type="password"
						autocomplete="off"
						label={t.ai.apiKey}
						help={editing?.key_set ? `${t.ai.apiKeySet} ${t.ai.apiKeyHelp}` : t.ai.apiKeyHelp}
						bind:value={pKey}
					/>
					{#if editing?.key_set}
						<label class="check">
							<input type="checkbox" bind:checked={pRemoveKey} />
							{t.ai.removeKey}
						</label>
					{/if}
					{#if pKind === 'anthropic'}
						<div class="field">
							<label for="ai-effort">{t.ai.effort}</label>
							<select id="ai-effort" bind:value={pEffort} aria-describedby="ai-effort-help">
								<option value="">{t.ai.efforts.medium}</option>
								<option value="low">{t.ai.efforts.low}</option>
								<option value="high">{t.ai.efforts.high}</option>
							</select>
							<span class="help" id="ai-effort-help">{t.ai.effortHelp}</span>
						</div>
					{/if}
					{#if pInsecure}
						<label class="check">
							<input type="checkbox" bind:checked={pAllowInsecure} />
							<span>
								{t.ai.insecureKey}<br />
								<span class="muted small">{t.ai.insecureKeyHelp}</span>
							</span>
						</label>
					{/if}
					<label class="check">
						<input type="checkbox" bind:checked={pStructured} />
						<span>
							{t.ai.structured}<br />
							<span class="muted small">{t.ai.structuredHelp}</span>
						</span>
					</label>
					{#if pMessage}
						<p
							class={pMessage.kind === 'error' ? 'bad' : 'ok'}
							role={pMessage.kind === 'error' ? 'alert' : 'status'}
						>
							{pMessage.text}
						</p>
					{/if}
					<div class="actions">
						<button type="submit" class="btn btn-primary" disabled={pBusy}>
							{pBusy ? t.app.saving : t.ai.saveProvider}
						</button>
						<button
							type="button"
							class="btn btn-ghost"
							onclick={() => {
								formOpen = false;
								editing = null;
							}}
						>
							{t.ai.cancel}
						</button>
					</div>
				</form>
			{:else}
				<div>
					<button type="button" class="btn" onclick={openAdd} data-testid="ai-add-provider">
						{t.ai.add}
					</button>
				</div>
			{/if}
		</section>

		<form class="card block" onsubmit={saveRoles} novalidate data-testid="ai-roles">
			<h2>{t.ai.rolesTitle}</h2>
			<p class="muted small">{t.ai.rolesHelp}</p>
			{#each ROLES as role (role)}
				<fieldset>
					<legend>{t.ai.roles[role]}</legend>
					<p class="muted small">{t.ai.roleHelp[role]}</p>
					<div class="grid">
						<div class="field">
							<label for={`ai-role-${role}-provider`}>{t.ai.provider}</label>
							<select
								id={`ai-role-${role}-provider`}
								bind:value={roleProvider[role]}
								onchange={() => roleProviderChanged(role)}
							>
								<option value="">{t.ai.none}</option>
								{#each settings.providers.filter((p) => role !== 'embedding' || p.kind !== 'anthropic') as p (p.id)}
									<option value={String(p.id)}>{p.name}</option>
								{/each}
							</select>
						</div>
						<TextField
							id={`ai-role-${role}-model`}
							label={t.ai.model}
							autocomplete="off"
							help={settings.providers.find((p) => String(p.id) === roleProvider[role])?.kind ===
							'anthropic'
								? fmt(t.ai.modelHelpAnthropic, { model: settings.defaults.anthropic_model })
								: ''}
							error={roleErrors[role]}
							bind:value={roleModel[role]}
						/>
					</div>
				</fieldset>
			{/each}
			<fieldset>
				<legend>{t.ai.reranker}</legend>
				<p class="muted small">{t.ai.rerankerHelp}</p>
				<div class="grid">
					<div class="field">
						<label for="ai-reranker-provider">{t.ai.provider}</label>
						<select id="ai-reranker-provider" bind:value={rerankProvider}>
							<option value="">{t.ai.none}</option>
							{#each settings.providers.filter((p) => p.kind === 'openai') as p (p.id)}
								<option value={String(p.id)}>{p.name}</option>
							{/each}
						</select>
					</div>
					<TextField
						id="ai-reranker-model"
						label={t.ai.model}
						autocomplete="off"
						error={rerankError}
						bind:value={rerankModel}
					/>
				</div>
			</fieldset>
			<TextField
				id="ai-vision-px"
				type="number"
				min={String(settings.defaults.vision_min_px)}
				max={settings.defaults.vision_max_px}
				inputmode="numeric"
				label={t.ai.visionPx}
				help={t.ai.visionPxHelp}
				error={visionPxError}
				bind:value={visionPx}
			/>
			{#if rMessage}
				<p
					class={rMessage.kind === 'error' ? 'bad' : 'ok'}
					role={rMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{rMessage.text}
				</p>
			{/if}
			<div>
				<button type="submit" class="btn btn-primary" disabled={rBusy}>
					{rBusy ? t.app.saving : t.ai.saveRoles}
				</button>
			</div>
		</form>

		<section class="card block" aria-labelledby="ai-queue-h" data-testid="ai-queue">
			<h2 id="ai-queue-h">{t.ai.queueTitle}</h2>
			<p class="muted small">{t.ai.queueHelp}</p>
			<p data-testid="ai-queue-state"><strong>{queueState}</strong></p>
			{#if queue.budget.monthly_reached}
				<p class="bad" role="status" data-testid="ai-monthly-reached">{t.ai.monthlyReached}</p>
			{:else if queue.budget.exhausted}
				<p class="bad" role="status">{t.ai.budgetReached}</p>
			{/if}
			<p class="muted small">
				{fmt(t.ai.budgetToday, {
					requests: queue.budget.requests_today,
					tokens: queue.budget.tokens_today
				})}
			</p>
			<p class="muted small" data-testid="ai-budget-month">
				{fmt(t.ai.budgetMonth, {
					requests: queue.budget.requests_month,
					tokens: queue.budget.tokens_month
				})}
			</p>
			{#if queue.embeddings.model && features.embeddings}
				<p class="muted small" data-testid="ai-embedding-progress">
					{fmt(t.ai.embeddingProgress, {
						embedded: queue.embeddings.embedded,
						chunks: queue.embeddings.chunks
					}) +
						(queue.embeddings.pages_waiting
							? ' ' + fmt(t.ai.embeddingWaiting, { count: queue.embeddings.pages_waiting })
							: '')}
				</p>
			{/if}
			{#if features.ingest && queue.ingest}
				{@const ing = queue.ingest}
				<div class="muted small" data-testid="ai-ingest-progress">
					<p>
						{fmt(t.ai.ingestProgress, { done: ing.pages_done, waiting: ing.pages_waiting })}
					</p>
					{#if ing.figures_done || ing.figures_waiting || ing.figures_failed}
						<p data-testid="ai-figure-progress">
							{fmt(t.ai.figureProgress, {
								done: ing.figures_done,
								waiting: ing.figures_waiting,
								failed: ing.figures_failed
							})}
						</p>
					{/if}
					{#if ing.skipped_language || ing.skipped_boilerplate || ing.skipped_failed}
						<p data-testid="ai-ingest-skipped">
							{fmt(t.ai.ingestSkipped, {
								language: ing.skipped_language,
								boilerplate: ing.skipped_boilerplate,
								failed: ing.skipped_failed
							})}
						</p>
					{/if}
					{#if ing.dropped}
						<p>{fmt(t.ai.ingestDropped, { count: ing.dropped })}</p>
					{/if}
					{#if ing.proposals}
						<p>{fmt(t.ai.ingestProposals, { count: ing.proposals })}</p>
					{/if}
				</div>
			{/if}
			<dl class="counts" data-testid="ai-queue-counts">
				{#each ['queued', 'running', 'done', 'failed', 'cancelled'] as const as k (k)}
					<div>
						<dt>{t.ai.counts[k]}</dt>
						<dd>{queue.counts[k]}</dd>
					</div>
				{/each}
			</dl>
			<div class="actions">
				{#if queue.paused}
					<button type="button" class="btn" disabled={qBusy} onclick={() => queueAction('resume')}>
						{t.ai.resume}
					</button>
				{:else}
					<button type="button" class="btn" disabled={qBusy} onclick={() => queueAction('pause')}>
						{t.ai.pause}
					</button>
				{/if}
				<button type="button" class="btn" disabled={qBusy} onclick={() => queueAction('test')}>
					{t.ai.testJob}
				</button>
				<button
					type="button"
					class="btn btn-ghost"
					disabled={qBusy}
					onclick={() => queueAction('refresh')}
				>
					{t.ai.refresh}
				</button>
			</div>
			{#if qMessage}
				<p
					class={qMessage.kind === 'error' ? 'bad' : 'ok'}
					role={qMessage.kind === 'error' ? 'alert' : 'status'}
				>
					{qMessage.text}
				</p>
			{/if}
			<h3>{t.ai.recentJobs}</h3>
			{#if queue.recent.length === 0}
				<p class="muted">{t.ai.noJobs}</p>
			{:else}
				<ul class="plain rows" data-testid="ai-jobs">
					{#each queue.recent as j (j.id)}
						<li>
							<span class="badge">{t.ai.jobStates[j.state]}</span>
							{fmt(t.ai.jobLine, {
								kind: j.kind,
								feature: featureLabel(j.feature),
								attempts: j.attempts,
								max: j.max_attempts
							})}
							<span class="muted small">
								<time datetime={new Date(j.created_at).toISOString()}>{when(j.created_at)}</time>
							</span>
							{#if j.error}<span class="bad small">{j.error}</span>{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="card block" aria-labelledby="ai-usage-h" data-testid="ai-usage">
			<h2 id="ai-usage-h">{t.ai.usageTitle}</h2>
			<p>
				{fmt(t.ai.usageToday, {
					requests: usage.today.requests,
					tokens_in: usage.today.tokens_in,
					tokens_out: usage.today.tokens_out
				})}
			</p>
			<h3>{t.ai.recentCalls}</h3>
			{#if usage.recent.length === 0}
				<p class="muted">{t.ai.noCalls}</p>
			{:else}
				<ul class="plain rows" data-testid="ai-calls">
					{#each usage.recent as c (c.id)}
						<li>
							<span class="badge" class:cloud={c.outcome !== 'ok'}>{t.ai.outcomes[c.outcome]}</span>
							{featureLabel(c.feature)} ·
							{fmt(t.ai.callLine, {
								operation: c.operation,
								model: c.model,
								host: c.host,
								tokens_in: c.tokens_in,
								tokens_out: c.tokens_out,
								ms: c.duration_ms
							})}
							<span class="muted small">
								<time datetime={new Date(c.at).toISOString()}>{when(c.at)}</time>
							</span>
							{#if c.error}<span class="bad small">{c.error}</span>{/if}
						</li>
					{/each}
				</ul>
			{/if}
			<p><a href={resolve('/manage/ledger')}>{t.ai.ledgerLink}</a></p>
		</section>

		<form
			class="card block danger-zone"
			onsubmit={deleteAll}
			novalidate
			aria-labelledby="ai-delete-h"
			data-testid="ai-delete-all"
		>
			<h2 id="ai-delete-h">{t.ai.deleteTitle}</h2>
			<p class="muted small">{t.ai.deleteHelp}</p>
			{#if enabled && settings.enabled}
				<p class="bad small" data-testid="ai-delete-still-on">{t.ai.deleteStillOn}</p>
			{/if}
			<TextField
				id="ai-delete-phrase"
				label={fmt(t.ai.deleteConfirmLabel, { phrase: settings.defaults.delete_phrase })}
				autocomplete="off"
				bind:value={deletePhrase}
			/>
			{#if dMessage}
				<p
					class={dMessage.kind === 'error' ? 'bad' : 'ok'}
					role={dMessage.kind === 'error' ? 'alert' : 'status'}
					data-testid="ai-delete-message"
				>
					{dMessage.text}
				</p>
			{/if}
			<div>
				<button
					type="submit"
					class="btn danger"
					disabled={dBusy || deletePhrase.trim() !== settings.defaults.delete_phrase}
				>
					{dBusy ? t.ai.deleting : t.ai.deleteButton}
				</button>
			</div>
		</form>
	{/if}
</div>

<style>
	.block {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 1rem;
		margin: 1rem 0;
		min-width: 0;
	}

	.block h2 {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	h3 {
		margin: 0.5rem 0 0;
		font-size: 14px;
		font-weight: 600;
	}

	fieldset {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.5rem 0.75rem;
		margin: 0;
		min-width: 0;
	}

	legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}

	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.small {
		font-size: 13px;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
		gap: 0 1rem;
	}

	.providers {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.provider {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem;
		min-width: 0;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		align-items: center;
	}

	.addr {
		margin: 0.25rem 0;
		overflow-wrap: anywhere;
	}

	.badge.cloud {
		background: var(--mh-surface);
		border-color: var(--mh-danger);
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.result p {
		margin: 0.2rem 0;
		overflow-wrap: anywhere;
	}

	.sub {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		border-top: 1px solid var(--mh-line);
		padding-top: 0.75rem;
	}

	.counts {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem 1.25rem;
		margin: 0;
	}

	.counts div {
		display: flex;
		gap: 0.35rem;
	}

	.counts dt {
		color: var(--mh-muted);
	}

	.counts dd {
		margin: 0;
		font-weight: 600;
	}

	.rows li {
		padding: 0.4rem 0;
		border-bottom: 1px solid var(--mh-line-2);
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.5rem;
		align-items: baseline;
		overflow-wrap: anywhere;
		min-width: 0;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.danger-zone {
		border-color: var(--mh-danger);
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
