<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Device } from '#lib/api/types.ts';
	import LabelTargetPicker from '#lib/components/LabelTargetPicker.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { labelPath, normalizeCode } from '#lib/stickers.ts';

	// Where /go/<code> lands when a sticker is unknown or not linked (or the
	// code is not a code at all). Editors can link it right here.

	const raw = $derived(page.params.id ?? '');
	const code = $derived(normalizeCode(raw));

	type Status = 'loading' | 'invalid' | 'unknown' | 'unassigned' | 'opening';
	let status = $state<Status>('loading');
	let error = $state('');
	let devices = $state<Device[]>([]);
	let deviceId = $state('');
	let target = $state('device');
	let submitted = $state(false);
	let busy = $state(false);
	let actionError = $state('');
	/** The unassigned label's caption, kept when linking it. */
	let caption: string | null = null;

	let generation = 0;

	/** Goes to an app path like `/device/5` or `/view/3#page=2`. */
	function open(path: string) {
		status = 'opening';
		void goto(resolve('/') + path.slice(1), { replace: true });
	}

	async function load(c: string | null) {
		const gen = ++generation;
		error = '';
		if (!c) {
			status = 'invalid';
			return;
		}
		status = 'loading';
		try {
			let next: Status = 'unknown';
			try {
				const label = await api().label(c);
				const path = labelPath(label);
				if (gen !== generation) return;
				if (path) return open(path);
				caption = label.caption;
				next = 'unassigned';
			} catch (e) {
				if (!(e instanceof ApiError && e.status === 404)) throw e;
			}
			if (session.canEdit) devices = await api().devices();
			if (gen === generation) status = next;
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			error = errorMessage(e);
		}
	}

	$effect(() => {
		void load(code);
	});

	const deviceError = $derived(submitted && !deviceId ? t.picker.deviceRequired : '');

	async function assign(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		if (!code) return;
		if (deviceError) {
			document.getElementById('landing-device')?.focus();
			return;
		}
		busy = true;
		actionError = '';
		const input = target.startsWith('pin:')
			? { pin_id: Number(target.slice(4)) }
			: { device_id: Number(deviceId) };
		try {
			const label =
				status === 'unknown'
					? await api().createLabel({ id: code, ...input })
					: await api().updateLabel(code, { ...input, caption });
			const path = labelPath(label);
			if (path) open(path);
		} catch (err) {
			if (!handleUnauthorized(err)) actionError = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title>{fmt(t.landing.title, { code: code ?? raw })} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	{#if error}
		<StateMessage kind="error" message={error} onretry={() => load(code)} />
	{:else if status === 'loading' || status === 'opening'}
		<StateMessage kind="loading" />
	{:else if status === 'invalid'}
		<h1>{t.landing.invalidTitle}</h1>
		<p>{fmt(t.landing.invalid, { code: raw })}</p>
		<a class="btn btn-primary" href={resolve('/')}>{t.landing.search}</a>
	{:else}
		<h1>{fmt(t.landing.title, { code: code ?? '' })}</h1>
		<p class="lead" data-testid="landing-status">
			{status === 'unknown' ? t.landing.unknown : t.landing.unassigned}
		</p>
		{#if session.canEdit}
			<form class="card" onsubmit={assign} novalidate aria-labelledby="assign-h">
				<h2 id="assign-h">{t.landing.assignTitle}</h2>
				<LabelTargetPicker id="landing" {devices} bind:deviceId bind:target error={deviceError} />
				{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
				<button type="submit" class="btn btn-primary" disabled={busy}>{t.landing.assign}</button>
			</form>
		{:else}
			<p class="muted">{t.landing.askEditor}</p>
		{/if}
		<p class="more"><a href={resolve('/')}>{t.landing.search}</a></p>
	{/if}
</div>

<style>
	.lead {
		font-size: 1.15rem;
	}

	.more a {
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
	}
</style>
