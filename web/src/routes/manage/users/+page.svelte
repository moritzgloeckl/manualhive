<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Role, SpaceView, User } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { MIN_PASSWORD, passwordLength } from '#lib/validate.ts';
	import { choicesFrom, defaultChoices, membershipsFrom, type SpaceChoice } from '#lib/spaces.ts';

	const ROLES: Role[] = ['reader', 'editor', 'admin'];

	let users = $state<User[] | null>(null);
	/** Every space; the membership controls show from two spaces on. */
	let spaces = $state<SpaceView[]>([]);
	const multi = $derived(spaces.length > 1);
	/** New person's role per space. */
	let newSpaces = $state<Record<number, SpaceChoice>>({});
	/** User whose spaces are being edited, and the choices. */
	let spacesFor = $state<number | null>(null);
	let spaceChoices = $state<Record<number, SpaceChoice>>({});
	let error = $state('');
	let actionError = $state('');
	let notice = $state('');
	let busy = $state(false);

	let username = $state('');
	let displayName = $state('');
	let email = $state('');
	let password = $state('');
	let role = $state<Role>('reader');
	let submitted = $state(false);
	let serverField = $state<{
		field: 'username' | 'password' | 'email';
		message: string;
	} | null>(null);

	/** User whose e-mail address is being set. */
	let emailFor = $state<number | null>(null);
	let emailValue = $state('');
	let emailError = $state('');

	/** A loose shape check; the server has the final word. */
	const emailOk = (v: string) => !v || /^[^\s@]+@[^\s@]+$/.test(v);

	/** User whose password is being set. */
	let resetFor = $state<number | null>(null);
	let resetPassword = $state('');
	let resetSubmitted = $state(false);

	const errors = $derived({
		username:
			serverField?.field === 'username'
				? serverField.message
				: !username.trim()
					? t.users.usernameRequired
					: [...username.trim()].length > 64
						? t.users.usernameInvalid
						: '',
		email:
			serverField?.field === 'email'
				? serverField.message
				: emailOk(email.trim())
					? ''
					: t.users.emailInvalid,
		password:
			serverField?.field === 'password'
				? serverField.message
				: passwordLength(password) < MIN_PASSWORD
					? t.users.passwordTooShort
					: ''
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');
	const resetError = $derived(
		resetSubmitted && passwordLength(resetPassword) < MIN_PASSWORD ? t.users.passwordTooShort : ''
	);

	const nameOf = (u: User) => u.display_name ?? u.username;

	async function load() {
		error = '';
		try {
			const [u, sp] = await Promise.all([api().users(), api().spaces()]);
			const fresh = spaces.length !== sp.length;
			users = u;
			spaces = sp;
			if (fresh || Object.keys(newSpaces).length === 0) newSpaces = defaultChoices(sp);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.users.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function run(f: () => Promise<void>, ok?: string) {
		busy = true;
		actionError = '';
		notice = '';
		try {
			await f();
			if (ok) notice = ok;
			await load();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			actionError =
				e instanceof ApiError && e.status === 409 && /admin/i.test(e.message)
					? t.users.lastAdmin
					: errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function create(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		serverField = null;
		const first = (['username', 'email', 'password'] as const).find((k) => errors[k]);
		if (first) {
			document.getElementById(`user-${first === 'username' ? 'name' : first}`)?.focus();
			return;
		}
		busy = true;
		actionError = '';
		notice = '';
		try {
			const u = await api().createUser({
				username: username.trim(),
				password,
				role,
				display_name: displayName.trim() || undefined,
				email: email.trim() || undefined,
				spaces: multi ? membershipsFrom(spaces, newSpaces) : undefined
			});
			notice = fmt(t.users.created, { name: nameOf(u) });
			username = '';
			displayName = '';
			email = '';
			password = '';
			role = 'reader';
			newSpaces = defaultChoices(spaces);
			submitted = false;
			await load();
		} catch (err) {
			if (handleUnauthorized(err)) return;
			if (err instanceof ApiError && /e-?mail/i.test(err.message)) {
				serverField = { field: 'email', message: err.message };
				document.getElementById('user-email')?.focus();
			} else if (err instanceof ApiError && (err.status === 409 || /username/i.test(err.message))) {
				serverField = { field: 'username', message: err.message };
				document.getElementById('user-name')?.focus();
			} else if (err instanceof ApiError && /password/i.test(err.message)) {
				serverField = { field: 'password', message: err.message };
				document.getElementById('user-password')?.focus();
			} else {
				actionError = errorMessage(err);
			}
		} finally {
			busy = false;
		}
	}

	function setRole(u: User, r: Role) {
		void run(
			() =>
				api()
					.updateUser(u.id, { role: r })
					.then(() => {}),
			t.app.saved
		);
	}

	function toggleDisabled(u: User) {
		void run(
			() =>
				api()
					.updateUser(u.id, { disabled: !u.disabled })
					.then(() => {}),
			t.app.saved
		);
	}

	async function startReset(u: User) {
		resetFor = u.id;
		resetPassword = '';
		resetSubmitted = false;
		await tick();
		document.getElementById(`reset-${u.id}`)?.focus();
	}

	async function saveReset(e: SubmitEvent, u: User) {
		e.preventDefault();
		resetSubmitted = true;
		if (resetError) {
			document.getElementById(`reset-${u.id}`)?.focus();
			return;
		}
		await run(
			async () => {
				await api().updateUser(u.id, { password: resetPassword });
				resetFor = null;
			},
			fmt(t.users.resetDone, { name: nameOf(u) })
		);
	}

	async function startEmail(u: User) {
		emailFor = u.id;
		emailValue = u.email ?? '';
		emailError = '';
		await tick();
		document.getElementById(`email-${u.id}`)?.focus();
	}

	async function saveEmail(e: SubmitEvent, u: User) {
		e.preventDefault();
		const value = emailValue.trim();
		if (!emailOk(value)) {
			emailError = t.users.emailInvalid;
			document.getElementById(`email-${u.id}`)?.focus();
			return;
		}
		emailError = '';
		busy = true;
		actionError = '';
		notice = '';
		try {
			await api().updateUser(u.id, { email: value || null });
			emailFor = null;
			notice = t.users.emailSaved;
			await load();
		} catch (err) {
			if (handleUnauthorized(err)) return;
			emailError =
				err instanceof ApiError && err.status === 409 ? t.users.emailTaken : errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function startSpaces(u: User) {
		actionError = '';
		try {
			const m = await api().userSpaces(u.id);
			spaceChoices = choicesFrom(spaces, m.spaces);
			spacesFor = u.id;
			await tick();
			document.getElementById(`spaces-${u.id}-${spaces[0]?.id}`)?.focus();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		}
	}

	async function saveSpaces(e: SubmitEvent, u: User) {
		e.preventDefault();
		await run(async () => {
			await api().setUserSpaces(u.id, membershipsFrom(spaces, spaceChoices));
			spacesFor = null;
		}, t.spaces.saved);
	}

	async function remove(u: User) {
		const ok = await confirmDestructive(
			fmt(t.users.deleteConfirm, { name: nameOf(u) }),
			t.users.delete
		);
		if (ok) await run(() => api().deleteUser(u.id), undefined);
	}
</script>

<svelte:head>
	<title>{t.users.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.users.title}</h1>
	<p class="muted">{t.users.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !users}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if notice}<p class="notice" role="status">{notice}</p>{/if}
		<ul class="rows" data-testid="users">
			{#each users as u (u.id)}
				{@const me = u.id === session.user?.id}
				<li class="user card" data-testid="user">
					<div class="who">
						<span class="row-title">
							{nameOf(u)}
							{#if me}<span class="muted">{t.users.you}</span>{/if}
							{#if u.disabled}<span class="badge">{t.users.disabled}</span>{/if}
						</span>
						{#if u.display_name || u.email}
							<span class="row-sub">
								{[u.display_name ? u.username : null, u.email].filter(Boolean).join(' · ')}
							</span>
						{/if}
					</div>
					<div class="controls">
						<div class="field role">
							<label for="role-{u.id}" class="visually-hidden">
								{fmt(t.users.roleLabel, { name: nameOf(u) })}
							</label>
							<select
								id="role-{u.id}"
								value={u.role}
								disabled={busy || me}
								onchange={(e) => setRole(u, e.currentTarget.value as Role)}
							>
								{#each ROLES as r (r)}
									<option value={r}>{t.users.roles[r]}</option>
								{/each}
							</select>
						</div>
						{#if multi}
							<button
								type="button"
								class="btn small"
								disabled={busy}
								aria-label={fmt(t.spaces.membershipLabel, { name: nameOf(u) })}
								onclick={() => startSpaces(u)}
							>
								{t.spaces.membership}
							</button>
						{/if}
						<button
							type="button"
							class="btn small"
							disabled={busy}
							aria-label={fmt(t.users.setEmailLabel, { name: nameOf(u) })}
							onclick={() => startEmail(u)}
						>
							{t.users.setEmail}
						</button>
						<button
							type="button"
							class="btn small"
							disabled={busy}
							aria-label={fmt(t.users.resetLabel, { name: nameOf(u) })}
							onclick={() => startReset(u)}
						>
							{t.users.resetPassword}
						</button>
						{#if !me}
							<button
								type="button"
								class="btn small"
								disabled={busy}
								aria-label={fmt(u.disabled ? t.users.enableLabel : t.users.disableLabel, {
									name: nameOf(u)
								})}
								onclick={() => toggleDisabled(u)}
							>
								{u.disabled ? t.users.enable : t.users.disable}
							</button>
							<button
								type="button"
								class="btn small danger"
								disabled={busy}
								aria-label={fmt(t.users.deleteLabel, { name: nameOf(u) })}
								onclick={() => remove(u)}
							>
								{t.users.delete}
							</button>
						{/if}
					</div>
					{#if spacesFor === u.id}
						<form class="reset" onsubmit={(e) => saveSpaces(e, u)} data-testid="user-spaces">
							<fieldset>
								<legend>{fmt(t.spaces.membershipFor, { name: nameOf(u) })}</legend>
								<p class="muted">
									{u.role === 'admin' ? t.spaces.adminSeesAll : t.spaces.membershipHelp}
								</p>
								{#each spaces as sp (sp.id)}
									<div class="field space-role">
										<label for="spaces-{u.id}-{sp.id}">{sp.name}</label>
										<select id="spaces-{u.id}-{sp.id}" bind:value={spaceChoices[sp.id]}>
											<option value="">{t.spaces.none}</option>
											<option value="editor">{t.spaces.editor}</option>
											<option value="reader">{t.spaces.reader}</option>
										</select>
									</div>
								{/each}
							</fieldset>
							<div class="form-actions">
								<button type="submit" class="btn btn-primary" disabled={busy}>{t.app.save}</button>
								<button type="button" class="btn" onclick={() => (spacesFor = null)}>
									{t.app.cancel}
								</button>
							</div>
						</form>
					{/if}
					{#if emailFor === u.id}
						<form class="reset" onsubmit={(e) => saveEmail(e, u)} novalidate>
							<TextField
								id="email-{u.id}"
								type="email"
								label={fmt(t.users.emailFor, { name: nameOf(u) })}
								help={t.users.emailHelp}
								bind:value={emailValue}
								error={emailError}
								autocomplete="off"
							/>
							<div class="form-actions">
								<button type="submit" class="btn btn-primary" disabled={busy}>{t.app.save}</button>
								<button type="button" class="btn" onclick={() => (emailFor = null)}>
									{t.app.cancel}
								</button>
							</div>
						</form>
					{/if}
					{#if resetFor === u.id}
						<form class="reset" onsubmit={(e) => saveReset(e, u)} novalidate>
							<TextField
								id="reset-{u.id}"
								type="password"
								label={fmt(t.users.newPassword, { name: nameOf(u) })}
								bind:value={resetPassword}
								error={resetError}
								autocomplete="new-password"
							/>
							<div class="form-actions">
								<button type="submit" class="btn btn-primary" disabled={busy}>{t.app.save}</button>
								<button type="button" class="btn" onclick={() => (resetFor = null)}>
									{t.app.cancel}
								</button>
							</div>
						</form>
					{/if}
				</li>
			{/each}
		</ul>

		<section class="section" aria-labelledby="add-user-h">
			<h2 id="add-user-h">{t.users.addTitle}</h2>
			<form class="card" onsubmit={create} novalidate data-testid="add-user">
				<div class="grid">
					<TextField
						id="user-name"
						label={t.users.username}
						help={t.users.usernameHelp}
						bind:value={username}
						error={shown('username')}
						autocomplete="off"
						autocapitalize="off"
						spellcheck="false"
						oninput={() => serverField?.field === 'username' && (serverField = null)}
					/>
					<TextField
						id="user-display"
						label={t.users.displayName}
						bind:value={displayName}
						autocomplete="off"
					/>
				</div>
				<TextField
					id="user-email"
					type="email"
					label={t.users.email}
					help={t.users.emailHelp}
					bind:value={email}
					error={shown('email')}
					autocomplete="off"
					oninput={() => serverField?.field === 'email' && (serverField = null)}
				/>
				<TextField
					id="user-password"
					type="password"
					label={t.users.password}
					help={t.users.passwordHelp}
					bind:value={password}
					error={shown('password')}
					autocomplete="new-password"
				/>
				<fieldset>
					<legend>{t.users.role}</legend>
					{#each ROLES as r (r)}
						<label class="check radio">
							<input type="radio" name="role" value={r} bind:group={role} />
							<span><strong>{t.users.roles[r]}</strong> · {t.users.roleHelp[r]}</span>
						</label>
					{/each}
				</fieldset>
				{#if multi && role !== 'admin'}
					<fieldset data-testid="new-user-spaces">
						<legend>{t.spaces.membership}</legend>
						<p class="muted">{t.spaces.membershipHelp}</p>
						{#each spaces as sp (sp.id)}
							<div class="field space-role">
								<label for="new-space-{sp.id}">{sp.name}</label>
								<select id="new-space-{sp.id}" bind:value={newSpaces[sp.id]}>
									<option value="">{t.spaces.none}</option>
									<option value="editor">{t.spaces.editor}</option>
									<option value="reader">{t.spaces.reader}</option>
								</select>
							</div>
						{/each}
					</fieldset>
				{/if}
				<button type="submit" class="btn btn-primary" disabled={busy}>{t.users.create}</button>
			</form>
		</section>
	{/if}
</div>

<style>
	.user {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.6rem 1rem;
		padding: 0.85rem 1rem;
	}

	.controls {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
	}

	.role {
		margin: 0;
	}

	.reset {
		flex-basis: 100%;
		border-top: 1px solid var(--mh-line);
		padding-top: 0.75rem;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		column-gap: 1rem;
	}

	fieldset {
		border: none;
		margin: 0 0 1rem;
		padding: 0;
	}

	legend {
		font-weight: 600;
		margin-bottom: 0.25rem;
	}

	.space-role {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.25rem 0.75rem;
		margin-bottom: 0.5rem;
	}

	.space-role label {
		min-width: 10rem;
	}

	.radio input {
		width: 1.35rem;
		height: 1.35rem;
		accent-color: var(--mh-text);
		flex: none;
	}
</style>
