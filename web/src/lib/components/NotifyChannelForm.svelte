<script lang="ts">
	import TextField from '#lib/components/TextField.svelte';
	import { t } from '#lib/i18n/index.ts';
	import {
		DEFAULT_PORT,
		KINDS,
		eventsFor,
		fieldsFor,
		hasSecret,
		problems,
		randomSecret,
		secretRequired,
		type ChannelForm,
		type Field,
		type Problem
	} from '#lib/notify.ts';

	let {
		form = $bindable(),
		id,
		title,
		submitLabel,
		busy = false,
		editing = false,
		secretSet = false,
		saved = undefined,
		error = '',
		onsubmit,
		oncancel
	}: {
		form: ChannelForm;
		/** Prefix for element ids (unique per form on the page). */
		id: string;
		title: string;
		submitLabel: string;
		busy?: boolean;
		/** The type cannot change once saved. */
		editing?: boolean;
		secretSet?: boolean;
		/** The channel as saved (editing): a changed server needs the secret again. */
		saved?: ChannelForm;
		error?: string;
		onsubmit: () => void;
		oncancel?: () => void;
	} = $props();

	let submitted = $state(false);
	const found = $derived(problems(form, secretSet, saved));
	const message = (p: Problem | undefined): string => {
		switch (p) {
			case 'required':
				return t.notify.required;
			case 'url':
				return t.notify.urlInvalid;
			case 'port':
				return t.notify.portInvalid;
			case 'short':
				return t.notify.secretShort;
			case 'events':
				return t.notify.eventsRequired;
			case 'reenter':
				return t.notify.secretReenter;
			default:
				return '';
		}
	};
	const shown = (k: string) => (submitted ? message(found[k]) : '');

	const label = (f: Field): string =>
		f === 'url' ? t.notify.fields.url : ((t.notify.fields as Record<string, unknown>)[f] as string);
	const urlHelp = $derived(
		[(t.notify.fields.urlHelp as Record<string, string>)[form.kind] ?? '', t.notify.urlTokenHint]
			.filter(Boolean)
			.join(' ')
	);

	function changeKind(kind: string) {
		form.kind = kind as ChannelForm['kind'];
		form.events = [...eventsFor(form.kind)];
	}

	function changeTls(mode: string) {
		const oldDefault = DEFAULT_PORT[form.values.tls];
		if (!form.values.port || form.values.port === oldDefault) form.values.port = DEFAULT_PORT[mode];
		form.values.tls = mode;
	}

	function toggleEvent(e: ChannelForm['events'][number], on: boolean) {
		form.events = on
			? eventsFor(form.kind).filter((x) => x === e || form.events.includes(x))
			: form.events.filter((x) => x !== e);
	}

	function submit(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		const first = Object.keys(found)[0];
		if (first) {
			document.getElementById(`${id}-${first}`)?.focus();
			return;
		}
		onsubmit();
	}
</script>

<form class="card channel-form" onsubmit={submit} novalidate data-testid="channel-form">
	<h3 class="form-h">{title}</h3>
	{#if error}<p class="alert" role="alert">{error}</p>{/if}
	<TextField
		id="{id}-name"
		label={t.notify.name}
		placeholder={t.notify.namePlaceholder}
		bind:value={form.name}
		error={shown('name')}
		autocomplete="off"
	/>
	<div class="field">
		<label for="{id}-kind">{t.notify.kind}</label>
		<select
			id="{id}-kind"
			value={form.kind}
			disabled={editing}
			aria-describedby="{id}-kind-help"
			onchange={(e) => changeKind(e.currentTarget.value)}
		>
			{#each KINDS as k (k)}
				<option value={k}>{t.notify.kinds[k]}</option>
			{/each}
		</select>
		<span class="help" id="{id}-kind-help">{t.notify.kindHelp[form.kind]}</span>
	</div>

	{#each fieldsFor(form.kind) as f (f)}
		{#if f === 'tls'}
			<div class="field">
				<label for="{id}-tls">{t.notify.fields.tls}</label>
				<select
					id="{id}-tls"
					value={form.values.tls}
					onchange={(e) => changeTls(e.currentTarget.value)}
				>
					{#each ['starttls', 'tls', 'none'] as m (m)}
						<option value={m}>{(t.notify.fields.tlsModes as Record<string, string>)[m]}</option>
					{/each}
				</select>
			</div>
		{:else}
			<TextField
				id="{id}-{f}"
				label={label(f)}
				type={f === 'url' ? 'url' : f === 'port' ? 'number' : 'text'}
				help={f === 'url' ? urlHelp : ''}
				bind:value={form.values[f]}
				error={shown(f)}
				autocomplete="off"
				inputmode={f === 'port' ? 'numeric' : undefined}
			/>
		{/if}
	{/each}

	{#if hasSecret(form.kind)}
		<div class="secret">
			<TextField
				id="{id}-secret"
				label={t.notify.secret[form.kind]}
				type="password"
				help={secretSet ? t.notify.secretSaved : t.notify.secretWriteOnly}
				bind:value={form.secret}
				error={shown('secret')}
				autocomplete="new-password"
				required={secretRequired(form.kind) && !secretSet}
			/>
			{#if form.kind === 'webhook'}
				<button type="button" class="btn small" onclick={() => (form.secret = randomSecret())}>
					{t.notify.generate}
				</button>
			{/if}
		</div>
	{/if}

	<fieldset class="events" aria-describedby={shown('events') ? `${id}-events-error` : undefined}>
		<legend>{t.notify.events}</legend>
		{#each eventsFor(form.kind) as ev (ev)}
			<label class="check">
				<input
					type="checkbox"
					id="{id}-ev-{ev}"
					checked={form.events.includes(ev)}
					onchange={(e) => toggleEvent(ev, e.currentTarget.checked)}
				/>
				{t.notify.eventNames[ev]}
			</label>
		{/each}
		{#if shown('events')}
			<span class="field-error" id="{id}-events-error">{shown('events')}</span>
		{/if}
	</fieldset>

	<div class="form-actions">
		<button type="submit" class="btn btn-primary" disabled={busy}>{submitLabel}</button>
		{#if oncancel}
			<button type="button" class="btn" onclick={oncancel}>{t.app.cancel}</button>
		{/if}
	</div>
</form>

<style>
	.channel-form {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.form-h {
		margin: 0 0 0.5rem;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.secret {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0 0.5rem;
	}

	.secret :global(.field) {
		flex: 1 1 16rem;
	}

	.secret .btn {
		margin-bottom: 1rem;
	}

	.events {
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 0.5rem 0.9rem 0.75rem;
		margin: 0.25rem 0 0.75rem;
		display: flex;
		flex-direction: column;
		gap: 0.15rem;
	}

	.events legend {
		font-weight: 600;
		padding: 0 0.25rem;
	}
</style>
