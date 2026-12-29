<script lang="ts">
	// The AI setup wizard: tier → model server → models → features.
	// Models and features are saved in the last step; a model server added
	// in step 2 and turning AI on to check it in step 3 take effect at once
	// (both said on screen). Saving sets every role: a model for the chosen
	// server, a role on another server only when the admin keeps it, and
	// null (switched off) for the rest, so no earlier choice stays active.
	import { tick } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import { ApiError } from '#lib/api/client.ts';
	import type {
		AiHardware,
		AiProbeResult,
		AiProviderKind,
		AiRole,
		AiSettings,
		AiTier
	} from '#lib/api/types.ts';
	import {
		KINDS,
		ROLES,
		TIERS,
		defaultAddress,
		hardwareLines,
		isDefaultAddress,
		otherRoles,
		pagesOnly,
		probeLines,
		recommendationFor,
		rolesToSave,
		suggestedFeatures
	} from '#lib/ai.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	let {
		settings,
		onchanged,
		onsaved
	}: {
		settings: AiSettings;
		/** Something outside the wizard changed (a provider added, AI on). */
		onchanged: (s: AiSettings) => void;
		/** The configuration was saved. */
		onsaved: (s: AiSettings) => void | Promise<void>;
	} = $props();

	const w = t.ai.wizard;
	const STEPS = ['tier', 'provider', 'models', 'features'] as const;
	const NEW = 'new';

	let open = $state(false);
	let saved = $state(false);
	let step = $state(0);
	let busy = $state(false);
	let error = $state('');
	let heading = $state<HTMLHeadingElement | null>(null);

	// Step 1.
	let hw = $state<AiHardware | null>(null);
	let hwError = $state(false);
	let tier = $state<AiTier>('mini_pc');
	/** The person picked or confirmed a machine type: the detected one must not replace it. */
	let tierPicked = false;

	// Step 2.
	let providerChoice = $state<string>(NEW);
	let nKind = $state<AiProviderKind>('ollama');
	let nName = $state('');
	let nUrl = $state('');
	let nKey = $state('');
	let insecure = $state(false);
	let allowInsecure = $state(false);
	let added = $state('');

	// Step 3.
	let listed = $state<AiProbeResult | null>(null);
	let checking = $state(false);
	let measuring = $state(false);
	let measured = $state<AiProbeResult | null>(null);
	let measuredFor = $state('');
	let models = $state<Record<AiRole, string>>({ chat: '', vision: '', embedding: '' });
	/** Keep a role set on another server (default: switch it off). */
	let keep = $state<Record<AiRole, boolean>>({ chat: false, vision: false, embedding: false });

	// Step 4.
	let features = $state<Record<string, boolean>>({});
	let askPagesOnly = $state(false);

	const provider = $derived(settings.providers.find((p) => String(p.id) === providerChoice));
	const rec = $derived(recommendationFor(hw, tier));
	const noEmbeddings = $derived(provider?.kind === 'anthropic');
	const others = $derived(otherRoles(settings, provider?.id));
	const hidden = $derived<Record<AiRole, boolean>>({
		chat: false,
		vision: tier === 'pi',
		embedding: noEmbeddings
	});
	const chatKept = $derived(keep.chat && others.some((o) => o.role === 'chat'));
	/** Which roles will have a model after saving. */
	const willHave = $derived.by(() => {
		const has = { chat: false, vision: false, embedding: false };
		for (const role of ROLES) {
			const other = others.some((o) => o.role === role);
			has[role] = other && keep[role] ? true : !hidden[role] && models[role].trim() !== '';
		}
		return has;
	});
	const probeView = $derived(measured ? probeLines(measured) : null);
	const featureLabel = (k: string) => (t.ai.features as Record<string, string>)[k] ?? k;
	const roleLabel = (r: AiRole) =>
		r === 'chat' ? w.chatModel : r === 'vision' ? w.visionModel : w.embeddingModel;

	async function focusStep() {
		await tick();
		heading?.focus();
	}

	async function start() {
		open = true;
		tierPicked = false;
		saved = false;
		step = 0;
		error = '';
		measured = null;
		listed = null;
		const local = settings.providers.find((p) => !p.leaves_home_network);
		providerChoice = local ? String(local.id) : NEW;
		nKind = 'ollama';
		nName = '';
		nUrl = defaultAddress('ollama', settings.defaults);
		nKey = '';
		insecure = false;
		allowInsecure = false;
		added = '';
		await focusStep();
		if (!hw) {
			hwError = false;
			try {
				hw = await api().aiHardware();
				if (!tierPicked) tier = settings.tier ?? hw.tier;
			} catch (e) {
				if (handleUnauthorized(e)) return;
				hwError = true;
			}
		} else {
			tier = settings.tier ?? hw.tier;
		}
	}

	function kindChanged() {
		if (isDefaultAddress(nUrl, settings.defaults)) nUrl = defaultAddress(nKind, settings.defaults);
	}

	function presetModels() {
		const p = provider;
		for (const role of ROLES) {
			const r = settings.roles[role];
			models[role] = r && p && r.provider_id === p.id ? r.model : '';
			keep[role] = false;
		}
		if (p?.kind === 'anthropic' && !models.chat) models.chat = settings.defaults.anthropic_model;
	}

	function presetFeatures() {
		features = suggestedFeatures(rec, Object.keys(settings.features), willHave);
		askPagesOnly = pagesOnly(
			rec,
			!chatKept && measuredFor === models.chat.trim() ? measured : null,
			willHave.chat
		);
	}

	async function check(turnOn: boolean) {
		if (!provider || checking) return;
		checking = true;
		error = '';
		try {
			if (turnOn) onchanged(await api().setAiSettings({ enabled: true }));
			listed = await api().probeAiProvider(provider.id, { measure: false });
		} catch (e) {
			if (handleUnauthorized(e)) return;
			error = errorMessage(e);
		} finally {
			checking = false;
		}
	}

	async function measure() {
		const model = models.chat.trim();
		if (!provider || measuring || !model) return;
		measuring = true;
		error = '';
		try {
			measured = await api().probeAiProvider(provider.id, { model, measure: true });
			measuredFor = model;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			error = errorMessage(e);
		} finally {
			measuring = false;
		}
	}

	async function addProvider(): Promise<boolean> {
		try {
			const p = await api().createAiProvider({
				kind: nKind,
				name: nName.trim() || undefined,
				base_url: nUrl.trim(),
				api_key: nKey.trim() || undefined,
				allow_insecure_http: allowInsecure || undefined
			});
			onchanged(await api().aiSettings());
			providerChoice = String(p.id);
			added = p.name;
			return true;
		} catch (e) {
			if (handleUnauthorized(e)) return false;
			if (e instanceof ApiError && e.code === 'insecure_key') insecure = true;
			error = errorMessage(e);
			return false;
		}
	}

	async function next() {
		if (busy) return;
		error = '';
		busy = true;
		try {
			// Going on from step 1 confirms the machine type shown, also when
			// the hardware check answers later.
			if (STEPS[step] === 'tier') tierPicked = true;
			if (STEPS[step] === 'provider') {
				if (providerChoice === NEW && !(await addProvider())) return;
				if (!provider) {
					error = w.providerRequired;
					return;
				}
				presetModels();
				listed = null;
				measured = null;
				step += 1;
				await focusStep();
				if (settings.enabled) await check(false);
				return;
			}
			if (STEPS[step] === 'models') {
				if (!willHave.chat && !willHave.embedding) {
					error = w.modelRequired;
					return;
				}
				presetFeatures();
			}
			step += 1;
			await focusStep();
		} finally {
			busy = false;
		}
	}

	async function back() {
		error = '';
		step = Math.max(0, step - 1);
		await focusStep();
	}

	async function save() {
		if (busy || !provider) return;
		busy = true;
		error = '';
		// Keep only what is still shown (a role on the chosen server is never "other").
		const kept = { chat: false, vision: false, embedding: false };
		for (const o of others) kept[o.role] = keep[o.role];
		const roles = rolesToSave(provider.id, models, hidden, kept);
		try {
			const s = await api().setAiSettings({
				enabled: true,
				features,
				roles,
				tier,
				ask_pages_only: askPagesOnly
			});
			open = false;
			saved = true;
			await onsaved(s);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card block" aria-labelledby="ai-wizard-h" data-testid="ai-wizard">
	<h2 id="ai-wizard-h">{w.title}</h2>
	{#if !open}
		<p class="muted small">{w.intro}</p>
		{#if settings.tier}
			<p data-testid="ai-wizard-tier">{fmt(w.configuredFor, { tier: w.tiers[settings.tier] })}</p>
		{/if}
		{#if saved}<p class="ok" role="status">{w.saved}</p>{/if}
		<div>
			<button type="button" class="btn btn-primary" onclick={start}>
				{settings.tier ? w.restart : w.start}
			</button>
		</div>
	{:else}
		<ol class="steps">
			{#each STEPS as s, i (s)}
				<li class:current={i === step} aria-current={i === step ? 'step' : undefined}>
					<span class="num" aria-hidden="true">{i + 1}</span>
					{w.steps[s]}
				</li>
			{/each}
		</ol>
		<h3 tabindex="-1" bind:this={heading}>
			{fmt(w.stepOf, { n: step + 1, name: w.steps[STEPS[step]] })}
		</h3>

		{#if STEPS[step] === 'tier'}
			{#if hwError}
				<p class="muted" role="status">{w.hwError}</p>
			{:else if !hw}
				<StateMessage kind="loading" message={w.hwLoading} />
			{:else}
				<div class="facts" data-testid="ai-wizard-hardware">
					<strong>{w.detected}</strong>
					{#each hardwareLines(hw) as line, i (i)}
						<p>{line}</p>
					{/each}
					<p class="muted small">{w.reasons[hw.reason]}</p>
				</div>
			{/if}
			<fieldset>
				<legend>{w.tierLegend}</legend>
				{#each TIERS as tr (tr)}
					<label class="check">
						<input
							type="radio"
							name="ai-tier"
							value={tr}
							bind:group={tier}
							onchange={() => (tierPicked = true)}
						/>
						<span>
							<strong>{w.tiers[tr]}</strong>
							{#if hw?.tier === tr}<span class="badge">{w.recommended}</span>{/if}<br />
							<span class="muted small">{w.tierHelp[tr]}</span>
						</span>
					</label>
				{/each}
			</fieldset>
			{#if rec && (rec.models.length > 0 || rec.any_model)}
				<div class="suggest">
					<p class="small">{w.suggested}</p>
					<ul class="small">
						{#each rec.models as m (m.role + m.name)}
							<li>
								{fmt(w.suggestedLine, { name: m.name, size: m.size, role: roleLabel(m.role) })}
							</li>
						{/each}
						{#if rec.any_model}<li>{w.anyModel}</li>{/if}
					</ul>
				</div>
			{/if}
		{:else if STEPS[step] === 'provider'}
			<fieldset>
				<legend>{w.providerLegend}</legend>
				{#each settings.providers as p (p.id)}
					<label class="check">
						<input
							type="radio"
							name="ai-wizard-provider"
							value={String(p.id)}
							bind:group={providerChoice}
						/>
						<span>
							{fmt(w.useExisting, { name: p.name })}
							<span class="muted small">· {t.ai.kinds[p.kind]} · {p.base_url}</span>
							{#if p.leaves_home_network}
								<span class="badge cloud">{t.ai.leavesHome}</span>
							{/if}
						</span>
					</label>
				{/each}
				<label class="check">
					<input type="radio" name="ai-wizard-provider" value={NEW} bind:group={providerChoice} />
					<span>{w.addNew}</span>
				</label>
			</fieldset>
			{#if providerChoice === NEW}
				<div class="sub">
					<div class="field">
						<label for="ai-wizard-kind">{t.ai.kind}</label>
						<select
							id="ai-wizard-kind"
							bind:value={nKind}
							onchange={kindChanged}
							aria-describedby="ai-wizard-kind-help"
						>
							{#each KINDS as k (k)}
								<option value={k}>{t.ai.kinds[k]}</option>
							{/each}
						</select>
						<span class="help" id="ai-wizard-kind-help">{t.ai.kindHelp[nKind]}</span>
					</div>
					<TextField id="ai-wizard-name" label={t.ai.name} autocomplete="off" bind:value={nName} />
					<TextField
						id="ai-wizard-url"
						type="url"
						label={t.ai.address}
						help={t.ai.addressHelp}
						autocomplete="off"
						bind:value={nUrl}
					/>
					<TextField
						id="ai-wizard-key"
						type="password"
						autocomplete="off"
						label={t.ai.apiKey}
						help={t.ai.apiKeyHelp}
						bind:value={nKey}
					/>
					{#if insecure}
						<label class="check">
							<input type="checkbox" bind:checked={allowInsecure} />
							<span>
								{t.ai.insecureKey}<br />
								<span class="muted small">{t.ai.insecureKeyHelp}</span>
							</span>
						</label>
					{/if}
				</div>
			{/if}
		{:else if STEPS[step] === 'models'}
			{#if added}
				<p class="ok small" role="status">{fmt(w.providerAdded, { name: added })}</p>
			{/if}
			{#if !settings.enabled}
				<p class="muted small">{w.needAi}</p>
			{/if}
			<div class="actions">
				<button
					type="button"
					class="btn"
					disabled={checking}
					onclick={() => check(!settings.enabled)}
				>
					{checking ? w.checking : settings.enabled ? w.check : w.turnOnAndCheck}
				</button>
			</div>
			{#if listed}
				<p role="status" data-testid="ai-wizard-models">
					{listed.models_error
						? w.noModelsListed
						: fmt(w.modelsFound, { count: listed.models.length })}
				</p>
				<datalist id="ai-wizard-model-list">
					{#each listed.models as m (m.name)}
						<option value={m.name}></option>
					{/each}
				</datalist>
			{/if}
			{#each ROLES as role (role)}
				{@const other = others.find((o) => o.role === role)}
				{#if other}
					<div class="current" data-testid={`ai-wizard-current-${role}`}>
						<p class="small">
							<strong>{roleLabel(role)}</strong> ·
							{fmt(w.currentRole, {
								model: other.model,
								provider: other.provider?.name ?? w.unknownProvider
							})}
							{#if other.provider?.leaves_home_network}
								<span class="badge cloud">{t.ai.leavesHome}</span>
							{/if}
						</p>
						<label class="check">
							<input
								type="checkbox"
								bind:checked={keep[role]}
								data-testid={`ai-wizard-keep-${role}`}
								aria-describedby={`ai-wizard-keep-${role}-help`}
							/>
							<span>
								{w.keepRole}<br />
								<span class="muted small" id={`ai-wizard-keep-${role}-help`}>
									{w.keepRoleHelp}
								</span>
							</span>
						</label>
					</div>
				{/if}
				{#if !(other && keep[role])}
					{#if role === 'chat'}
						<TextField
							id="ai-wizard-chat"
							label={w.chatModel}
							help={tier === 'pi' ? w.chatHelpPi : w.chatHelp}
							autocomplete="off"
							list="ai-wizard-model-list"
							bind:value={models.chat}
						/>
					{:else if role === 'vision' && !hidden.vision}
						<TextField
							id="ai-wizard-vision"
							label={w.visionModel}
							help={w.visionHelp}
							autocomplete="off"
							list="ai-wizard-model-list"
							bind:value={models.vision}
						/>
					{:else if role === 'embedding'}
						{#if noEmbeddings}
							<p class="muted small">{w.embeddingNone}</p>
						{:else}
							<TextField
								id="ai-wizard-embedding"
								label={w.embeddingModel}
								help={w.embeddingHelp}
								autocomplete="off"
								list="ai-wizard-model-list"
								bind:value={models.embedding}
							/>
						{/if}
					{/if}
				{/if}
			{/each}
			{#if settings.enabled && !chatKept}
				<div class="actions">
					<button
						type="button"
						class="btn"
						disabled={measuring || !models.chat.trim()}
						aria-describedby="ai-wizard-measure-help"
						onclick={measure}
					>
						{measuring ? w.measuring : w.measure}
					</button>
				</div>
				<p class="muted small" id="ai-wizard-measure-help">{w.measureHelp}</p>
			{/if}
			{#if probeView && !chatKept}
				<div class="result {probeView.verdict}" role="status" data-testid="ai-wizard-speed">
					{#each probeView.lines as line, i (i)}
						<p>{line}</p>
					{/each}
				</div>
			{/if}
		{:else}
			<fieldset>
				<legend>{w.featuresLegend}</legend>
				<ul class="plain">
					{#each Object.keys(features) as k (k)}
						<li>
							<label class="check">
								<input
									type="checkbox"
									bind:checked={features[k]}
									data-testid={`ai-wizard-feature-${k}`}
								/>
								<span>
									{featureLabel(k)}<br />
									<span class="muted small">
										{(t.ai.featureHelp as Record<string, string>)[k] ?? ''}
									</span>
								</span>
							</label>
						</li>
					{/each}
				</ul>
			</fieldset>
			<label class="check">
				<input type="checkbox" bind:checked={askPagesOnly} data-testid="ai-wizard-pages-only" />
				<span>
					{w.askPagesOnly}<br />
					<span class="muted small">{w.askPagesOnlyHelp}</span>
				</span>
			</label>
		{/if}

		{#if error}
			<p class="bad" role="alert">{error}</p>
		{/if}
		<div class="actions nav">
			{#if step > 0}
				<button type="button" class="btn" disabled={busy} onclick={back}>{w.back}</button>
			{/if}
			{#if step < STEPS.length - 1}
				<button type="button" class="btn btn-primary" disabled={busy} onclick={next}>
					{w.next}
				</button>
			{:else}
				<button type="button" class="btn btn-primary" disabled={busy} onclick={save}>
					{busy ? t.app.saving : w.save}
				</button>
			{/if}
			<button type="button" class="btn btn-ghost" onclick={() => (open = false)}>
				{w.cancel}
			</button>
		</div>
	{/if}
</section>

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
		margin: 0.25rem 0 0;
		font-size: 14px;
		font-weight: 600;
	}

	.steps {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.75rem;
		list-style: none;
		margin: 0;
		padding: 0;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.steps li {
		display: flex;
		align-items: center;
		gap: 0.3rem;
	}

	.steps li.current {
		color: var(--mh-text);
		font-weight: 600;
	}

	.num {
		display: inline-grid;
		place-items: center;
		width: 1.4rem;
		height: 1.4rem;
		border-radius: 50%;
		border: 1px solid var(--mh-line);
	}

	.current .num {
		border-color: var(--mh-text);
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

	.facts p,
	.result p {
		margin: 0.15rem 0;
		overflow-wrap: anywhere;
	}

	.suggest ul {
		margin: 0.25rem 0 0;
		padding-left: 1.25rem;
	}

	.suggest p {
		margin: 0;
	}

	.check {
		overflow-wrap: anywhere;
		min-width: 0;
	}

	.badge.cloud {
		border-color: var(--mh-danger);
	}

	.current {
		border-left: 3px solid var(--mh-line);
		padding-left: 0.6rem;
	}

	.current p {
		margin: 0;
		overflow-wrap: anywhere;
	}

	.sub {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.nav {
		border-top: 1px solid var(--mh-line);
		padding-top: 0.75rem;
	}

	.result.ok {
		color: var(--mh-ok);
	}

	.result.warn,
	.bad {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
	}
</style>
