<script lang="ts">
	import { onMount } from 'svelte';
	import { api, ApiError } from '#lib/api/index.ts';
	import type {
		GroupRole,
		RecoveryNotice,
		Role,
		SignInSettings,
		SignInTest,
		SignInView
	} from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	// Manage › Sign-in (admins): password rule, the OpenID Connect provider
	// (with a connection test and group → role mappings) and the trusted
	// header of a sign-in proxy. The client secret is write-only.

	const ROLES: Role[] = ['reader', 'editor', 'admin'];

	let view = $state<SignInView | null>(null);
	let form = $state<SignInSettings | null>(null);
	let scopes = $state('');
	let secret = $state('');
	let removeSecret = $state(false);
	let loadError = $state('');
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');
	let testing = $state(false);
	let test = $state<SignInTest | null>(null);
	let testError = $state('');
	let recovery = $state<RecoveryNotice[] | null>(null);
	let recoveryError = $state('');

	async function loadRecovery() {
		recoveryError = '';
		try {
			recovery = await api().signInRecovery();
		} catch (e) {
			if (!handleUnauthorized(e)) recoveryError = errorMessage(e);
		}
	}

	function recoveryText(n: RecoveryNotice): string {
		const known = t.signIn.recoveryActions[n.action];
		return known
			? fmt(known, { name: n.username ?? '' })
			: fmt(t.signIn.recoveryOther, { action: n.action });
	}

	function show(v: SignInView) {
		view = v;
		form = {
			password: { ...v.password },
			oidc: { ...v.oidc, group_roles: v.oidc.group_roles.map((g) => ({ ...g })) },
			trusted_header: { ...v.trusted_header }
		};
		scopes = v.oidc.scopes.join(' ');
		secret = '';
		removeSecret = false;
	}

	async function load() {
		loadError = '';
		try {
			show(await api().signInSettings());
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.signIn.loadError);
		}
	}

	onMount(() => {
		void load();
		void loadRecovery();
	});

	function addGroup() {
		form!.oidc.group_roles = [...form!.oidc.group_roles, { group: '', role: 'reader' }];
	}

	function removeGroup(g: GroupRole) {
		form!.oidc.group_roles = form!.oidc.group_roles.filter((x) => x !== g);
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!form) return;
		error = notice = '';
		busy = true;
		try {
			const body = {
				...form,
				oidc: {
					...form.oidc,
					scopes: scopes.split(/[\s,]+/).filter(Boolean),
					group_roles: form.oidc.group_roles.filter((g) => g.group.trim())
				},
				client_secret: removeSecret ? '' : secret.trim() || undefined
			};
			show(await api().setSignInSettings(body));
			notice = t.signIn.saved;
		} catch (err) {
			if (handleUnauthorized(err)) return;
			error =
				err instanceof ApiError && err.code === 'would_lock_out'
					? t.signIn.lockedOut
					: errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function runTest() {
		if (!form) return;
		testing = true;
		test = null;
		testError = '';
		try {
			test = await api().testSignIn(form.oidc.issuer.trim() || undefined);
		} catch (err) {
			if (!handleUnauthorized(err)) testError = errorMessage(err);
		} finally {
			testing = false;
		}
	}
</script>

<svelte:head>
	<title>{t.signIn.title} · {t.app.name}</title>
</svelte:head>

<div class="container narrow">
	<h1>{t.signIn.title}</h1>
	<p class="muted">{t.signIn.intro}</p>

	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={load} />
	{:else if !view || !form}
		<StateMessage kind="loading" />
	{:else}
		<form onsubmit={save} novalidate data-testid="sign-in-settings">
			<section class="section" aria-labelledby="pw-h">
				<h2 id="pw-h">{t.signIn.passwordTitle}</h2>
				<div class="card">
					<label class="check">
						<input
							type="checkbox"
							bind:checked={form.password.non_admins}
							aria-describedby="pw-help"
						/>
						<strong>{t.signIn.passwordNonAdmins}</strong>
					</label>
					<p class="help muted" id="pw-help">{t.signIn.passwordNonAdminsHelp}</p>
				</div>
			</section>

			<section class="section" aria-labelledby="oidc-h">
				<h2 id="oidc-h">{t.signIn.oidcTitle}</h2>
				<div class="card">
					<p class="muted">{t.signIn.oidcIntro}</p>
					{#if !view.public_url}
						<p class="warning">{t.signIn.oidcNoAddress}</p>
					{/if}
					{#if !view.outbound_enabled}
						<p class="warning">{t.signIn.oidcOutboundOff}</p>
					{/if}
					{#if view.redirect_uri}
						<div class="field">
							<span class="label">{t.signIn.oidcRedirect}</span>
							<code class="redirect" data-testid="redirect-uri">{view.redirect_uri}</code>
						</div>
					{/if}
					<label class="check">
						<input type="checkbox" bind:checked={form.oidc.enabled} />
						<strong>{t.signIn.oidcEnable}</strong>
					</label>
					<TextField
						id="oidc-name"
						label={t.signIn.oidcName}
						help={t.signIn.oidcNameHelp}
						bind:value={form.oidc.name}
						autocomplete="off"
					/>
					<TextField
						id="oidc-issuer"
						label={t.signIn.oidcIssuer}
						help={t.signIn.oidcIssuerHelp}
						bind:value={form.oidc.issuer}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<TextField
						id="oidc-client"
						label={t.signIn.oidcClientId}
						bind:value={form.oidc.client_id}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<TextField
						id="oidc-secret"
						type="password"
						label={t.signIn.oidcSecret}
						help={t.signIn.oidcSecretHelp}
						bind:value={secret}
						autocomplete="new-password"
					/>
					{#if view.has_client_secret}
						<p class="muted" data-testid="secret-stored">{t.signIn.oidcSecretStored}</p>
						<label class="check">
							<input type="checkbox" bind:checked={removeSecret} />
							<span>{t.signIn.oidcSecretRemove}</span>
						</label>
					{/if}
					<TextField
						id="oidc-scopes"
						label={t.signIn.oidcScopes}
						help={t.signIn.oidcScopesHelp}
						bind:value={scopes}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<div class="test">
						<button type="button" class="btn" onclick={runTest} disabled={testing}>
							{testing ? t.signIn.testing : t.signIn.test}
						</button>
						{#if test}
							<p class={test.ok ? 'notice' : 'alert'} role="status" data-testid="test-result">
								{test.ok
									? fmt(t.signIn.testOk, { keys: test.keys })
									: fmt(t.signIn.testFailed, { message: test.message ?? '' })}
							</p>
						{/if}
						{#if testError}<p class="alert" role="alert">{testError}</p>{/if}
					</div>
					<label class="check">
						<input
							type="checkbox"
							bind:checked={form.oidc.link_by_email}
							aria-describedby="link-email-help"
						/>
						<strong>{t.signIn.oidcLinkEmail}</strong>
					</label>
					<p class="help muted" id="link-email-help">{t.signIn.oidcLinkEmailHelp}</p>
					<label class="check">
						<input
							type="checkbox"
							bind:checked={form.oidc.auto_provision}
							aria-describedby="oidc-auto-help"
						/>
						<strong>{t.signIn.oidcAutoProvision}</strong>
					</label>
					<p class="help muted" id="oidc-auto-help">{t.signIn.oidcAutoProvisionHelp}</p>
					<div class="field">
						<label for="oidc-role">{t.signIn.defaultRole}</label>
						<select id="oidc-role" bind:value={form.oidc.default_role}>
							{#each ROLES as r (r)}<option value={r}>{t.users.roles[r]}</option>{/each}
						</select>
					</div>
					<TextField
						id="oidc-groups"
						label={t.signIn.groupsClaim}
						help={t.signIn.groupsClaimHelp}
						bind:value={form.oidc.groups_claim}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<fieldset>
						<legend>{t.signIn.groupRoles}</legend>
						<p class="help muted">{t.signIn.groupRolesHelp}</p>
						<ul class="groups">
							{#each form.oidc.group_roles as g, i (g)}
								<li class="group">
									<div class="field grow">
										<label for="group-{i}">{t.signIn.group}</label>
										<input id="group-{i}" type="text" bind:value={g.group} autocomplete="off" />
									</div>
									<div class="field">
										<label for="group-role-{i}" class="visually-hidden">
											{fmt(t.signIn.groupRole, { group: g.group })}
										</label>
										<select id="group-role-{i}" bind:value={g.role}>
											{#each ROLES as r (r)}<option value={r}>{t.users.roles[r]}</option>{/each}
										</select>
									</div>
									<button
										type="button"
										class="btn small danger"
										aria-label={fmt(t.signIn.groupRemove, { group: g.group })}
										onclick={() => removeGroup(g)}
									>
										{t.users.delete}
									</button>
								</li>
							{/each}
						</ul>
						<button type="button" class="btn small" onclick={addGroup}>{t.signIn.groupAdd}</button>
					</fieldset>
				</div>
			</section>

			<section class="section" aria-labelledby="th-h">
				<h2 id="th-h">{t.signIn.headerTitle}</h2>
				<div class="card">
					<p class="muted">{t.signIn.headerIntro}</p>
					{#if !view.trusted_proxies_configured}
						<p class="warning" data-testid="no-proxies">{t.signIn.headerNoProxies}</p>
					{/if}
					<label class="check">
						<input type="checkbox" bind:checked={form.trusted_header.enabled} />
						<strong>{t.signIn.headerEnable}</strong>
					</label>
					<TextField
						id="th-user"
						label={t.signIn.headerUser}
						help={t.signIn.headerUserHelp}
						bind:value={form.trusted_header.user_header}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<TextField
						id="th-name"
						label={t.signIn.headerName}
						help={t.signIn.headerNameHelp}
						bind:value={form.trusted_header.name_header}
						autocomplete="off"
						spellcheck="false"
						autocapitalize="off"
					/>
					<label class="check">
						<input
							type="checkbox"
							bind:checked={form.trusted_header.auto_provision}
							aria-describedby="th-auto-help"
						/>
						<strong>{t.signIn.headerAutoProvision}</strong>
					</label>
					<p class="help muted" id="th-auto-help">{t.signIn.headerAutoProvisionHelp}</p>
					<div class="field">
						<label for="th-role">{t.signIn.defaultRole}</label>
						<select id="th-role" bind:value={form.trusted_header.default_role}>
							{#each ROLES as r (r)}<option value={r}>{t.users.roles[r]}</option>{/each}
						</select>
					</div>
				</div>
			</section>

			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice}<p class="notice" role="status">{notice}</p>{/if}
			<button type="submit" class="btn btn-primary" disabled={busy}>
				{busy ? t.app.saving : t.signIn.save}
			</button>
		</form>
	{/if}

	<section class="section" aria-labelledby="recovery-h" data-testid="recovery-log">
		<h2 id="recovery-h">{t.signIn.recoveryTitle}</h2>
		<p class="muted help">{t.signIn.recoveryHelp}</p>
		{#if recoveryError}
			<StateMessage kind="error" message={recoveryError} onretry={loadRecovery} />
		{:else if !recovery}
			<StateMessage kind="loading" />
		{:else if recovery.length === 0}
			<p class="muted">{t.signIn.recoveryNone}</p>
		{:else}
			<ul class="rows">
				{#each recovery as n, i (i)}
					<li class="recovery">
						<span>{recoveryText(n)}</span>
						<time class="muted small" datetime={n.at}>{new Date(n.at).toLocaleString()}</time>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<style>
	.recovery {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.25rem 1rem;
		padding: 0.6rem 0;
		overflow-wrap: anywhere;
	}

	.help {
		margin: 0 0 1rem;
		font-size: 0.9rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		margin: 0 0 1rem;
	}

	.field label,
	.label {
		font-weight: 600;
	}

	.redirect {
		overflow-wrap: anywhere;
		font-family: var(--mh-mono);
	}

	.test {
		margin: 0 0 1rem;
	}

	.test p {
		margin-top: 0.75rem;
	}

	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}

	legend {
		font-weight: 600;
		padding: 0;
	}

	.groups {
		list-style: none;
		padding: 0;
		margin: 0 0 0.75rem;
	}

	.group {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0.5rem;
	}

	.grow {
		flex: 1 1 12rem;
	}

	.group .btn {
		margin-bottom: 1rem;
	}

	.warning {
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
		margin: 0 0 1rem;
		border: 1px solid var(--mh-honey-line);
		border-left-width: 4px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}
</style>
