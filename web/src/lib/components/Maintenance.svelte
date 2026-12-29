<script lang="ts">
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type {
		Assignee,
		IntervalUnit,
		Task,
		TaskSuggestion,
		TaskSuggestions
	} from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { daysUntil, formatDay } from '#lib/device.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { isDateOrEmpty, orNull } from '#lib/validate.ts';
	import { session } from '#lib/session.svelte.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import StateMessage from './StateMessage.svelte';
	import TextField from './TextField.svelte';

	let {
		deviceId,
		canEdit,
		onchange
	}: {
		deviceId: number;
		canEdit: boolean;
		/** Something outside the task list changed (history, consumables). */
		onchange?: () => void;
	} = $props();

	const UNITS: IntervalUnit[] = ['day', 'week', 'month', 'year'];

	let tasks = $state<Task[] | null>(null);
	let sugg = $state<TaskSuggestions | null>(null);
	let people = $state<Assignee[]>([]);
	let loadError = $state('');
	let error = $state('');
	let status = $state('');
	let busy = $state(false);
	/**
	 * Form: null closed, 'new' for a new task, `{ task }` for a task being
	 * edited, or the suggestion being edited before approval.
	 */
	let form = $state<'new' | { task: Task } | TaskSuggestion | null>(null);
	const editing = $derived(form !== null && form !== 'new' && 'task' in form ? form.task : null);
	const suggestionForm = $derived(
		form !== null && form !== 'new' && !('task' in form) ? form : null
	);
	let submitted = $state(false);
	let title = $state('');
	let every = $state('1');
	let unit = $state<IntervalUnit>('month');
	let nextDue = $state('');
	let assignee = $state('');
	const headingId = $props.id();

	const errors = $derived({
		title: title.trim() ? '' : t.maintenance.titleRequired,
		every: /^\d{1,4}$/.test(every.trim()) && Number(every) >= 1 ? '' : t.maintenance.everyInvalid,
		next: isDateOrEmpty(nextDue) ? '' : t.devices.dateInvalid
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');

	async function load(id: number) {
		loadError = '';
		try {
			const a = api();
			const [list, s, who] = await Promise.all([
				a.tasks(id),
				// Suggestions are for editors to approve; the home-network
				// reader may not list them.
				session.lan
					? Promise.resolve<TaskSuggestions>({ preset: null, suggestions: [] })
					: a.taskSuggestions(id),
				canEdit ? a.assignees(id).catch(() => [] as Assignee[]) : Promise.resolve([] as Assignee[])
			]);
			tasks = list;
			sugg = s;
			people = who;
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.maintenance.error);
		}
	}

	$effect(() => {
		void load(deviceId);
	});

	function intervalText(n: number, u: IntervalUnit): string {
		return n === 1
			? fmt(t.maintenance.intervalOne, { unit: t.maintenance.unitsOne[u] })
			: fmt(t.maintenance.interval, { count: n, unit: t.maintenance.units[u] });
	}

	function viewerHref(doc: number, page: number): string {
		return resolve('/view/[doc]', { doc: String(doc) }) + viewerHash(page);
	}

	function openNew() {
		form = 'new';
		submitted = false;
		title = '';
		every = '1';
		unit = 'month';
		nextDue = '';
		assignee = '';
		status = '';
	}

	function openEdit(s: TaskSuggestion) {
		form = s;
		submitted = false;
		title = s.title;
		every = String(s.every ?? 1);
		unit = s.unit ?? 'month';
		nextDue = '';
		assignee = '';
		status = '';
	}

	function openTask(task: Task) {
		form = { task };
		submitted = false;
		title = task.title;
		every = String(task.every);
		unit = task.unit;
		nextDue = task.next_due;
		assignee = task.assignee_id === null ? '' : String(task.assignee_id);
		status = '';
	}

	function sortTasks(list: Task[]): Task[] {
		return [...list].sort((a, b) => a.next_due.localeCompare(b.next_due) || a.id - b.id);
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		const first = (['title', 'every', 'next'] as const).find((k) => errors[k]);
		if (first) {
			document.getElementById(`task-${first}`)?.focus();
			return;
		}
		busy = true;
		error = '';
		const input = {
			title: title.trim(),
			every: Number(every.trim()),
			unit,
			next_due: orNull(nextDue),
			assignee_id: assignee ? Number(assignee) : null
		};
		try {
			if (form === 'new') {
				const task = await api().createTask(deviceId, input);
				tasks = sortTasks([...(tasks ?? []), task]);
			} else if (editing) {
				const was = editing;
				const task = await api().updateTask(was.id, {
					...input,
					// The page reference and notes are kept as they are.
					document_id: was.document_id,
					page_no: was.page_no,
					notes: was.notes
				});
				tasks = sortTasks((tasks ?? []).map((x) => (x.id === task.id ? task : x)));
				status = fmt(t.maintenance.saved, { title: task.title });
			} else if (suggestionForm) {
				await approve(suggestionForm, input);
			}
			form = null;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function approve(
		s: TaskSuggestion,
		edits: {
			title?: string;
			every?: number;
			unit?: IntervalUnit;
			next_due?: string | null;
			assignee_id?: number | null;
		} = {}
	) {
		const out = await api().approveSuggestion(deviceId, { key: s.key, ...edits });
		if (out.task) tasks = sortTasks([...(tasks ?? []), out.task]);
		if (out.consumable) onchange?.();
		if (sugg) sugg = { ...sugg, suggestions: sugg.suggestions.filter((x) => x.key !== s.key) };
	}

	async function quickApprove(s: TaskSuggestion) {
		if (s.kind === 'task' && s.every === null) {
			openEdit(s);
			return;
		}
		busy = true;
		error = '';
		try {
			await approve(s);
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function dismiss(s: TaskSuggestion) {
		busy = true;
		error = '';
		try {
			await api().dismissSuggestion(deviceId, s.key);
			if (sugg) sugg = { ...sugg, suggestions: sugg.suggestions.filter((x) => x.key !== s.key) };
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function done(task: Task) {
		busy = true;
		error = '';
		status = '';
		try {
			const out = await api().taskDone(task.id);
			tasks = sortTasks((tasks ?? []).map((x) => (x.id === task.id ? out.task : x)));
			status = fmt(t.maintenance.doneSaved, {
				title: out.task.title,
				date: formatDay(out.task.next_due)
			});
			onchange?.();
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function remove(task: Task) {
		if (
			!(await confirmDestructive(
				fmt(t.maintenance.removeConfirm, { title: task.title }),
				t.app.delete
			))
		)
			return;
		try {
			await api().deleteTask(task.id);
			tasks = (tasks ?? []).filter((x) => x.id !== task.id);
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		}
	}
</script>

{#snippet taskForm()}
	<form class="add" onsubmit={save} novalidate data-testid="task-form">
		<TextField
			id="task-title"
			label={t.maintenance.taskTitle}
			bind:value={title}
			error={shown('title')}
			maxlength={200}
		/>
		<div class="pair">
			<TextField
				id="task-every"
				label={t.maintenance.every}
				bind:value={every}
				error={shown('every')}
				inputmode="numeric"
			/>
			<div class="field">
				<label for="task-unit">{t.maintenance.unit}</label>
				<select id="task-unit" bind:value={unit}>
					{#each UNITS as u (u)}<option value={u}>{t.maintenance.units[u]}</option>{/each}
				</select>
			</div>
			<TextField
				id="task-next"
				type="date"
				label={t.maintenance.nextDue}
				help={t.maintenance.nextDueHelp}
				bind:value={nextDue}
				error={shown('next')}
			/>
			{#if people.length}
				<div class="field">
					<label for="task-assignee">{t.maintenance.assignee}</label>
					<select id="task-assignee" bind:value={assignee}>
						<option value="">{t.maintenance.nobody}</option>
						{#each people as p (p.id)}<option value={String(p.id)}>{p.name}</option>{/each}
					</select>
				</div>
			{/if}
		</div>
		<div class="form-actions">
			<button type="submit" class="btn btn-primary small" disabled={busy}>
				{busy
					? t.app.saving
					: form === 'new' || editing
						? t.maintenance.save
						: t.maintenance.approve}
			</button>
			<button type="button" class="btn small" onclick={() => (form = null)} disabled={busy}>
				{t.maintenance.cancel}
			</button>
		</div>
	</form>
{/snippet}

<section class="card" aria-labelledby={headingId} data-testid="maintenance">
	<h2 id={headingId}>{t.maintenance.title}</h2>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={() => load(deviceId)} />
	{:else if tasks === null || sugg === null}
		<StateMessage kind="loading" />
	{:else}
		{#if tasks.length}
			<ul class="items">
				{#each tasks as task (task.id)}
					{@const days = daysUntil(task.next_due) ?? 0}
					<li data-testid="task" data-due={task.next_due}>
						<div class="item-main">
							<span class="item-name">{task.title}</span>
							<span class="muted">{intervalText(task.every, task.unit)}</span>
						</div>
						<p class="meta">
							<span class:overdue={days < 0} data-testid="task-due">
								{days < 0
									? fmt(t.maintenance.overdue, { date: formatDay(task.next_due) })
									: days === 0
										? t.maintenance.dueToday
										: fmt(t.maintenance.due, { date: formatDay(task.next_due) })}
							</span>
							{#if task.last_done}
								<span class="muted">
									· {fmt(t.maintenance.lastDone, { date: formatDay(task.last_done) })}
								</span>
							{/if}
							{#if task.assignee_name}<span class="muted"> · {task.assignee_name}</span>{/if}
							{#if task.document_id !== null && task.page_no !== null}
								·
								<a class="pageref" href={viewerHref(task.document_id, task.page_no)}>
									{fmt(t.maintenance.page, { page: task.page_no })}<span class="visually-hidden">
										{fmt(t.maintenance.pageLink, { page: task.page_no })}
									</span>
								</a>
							{/if}
						</p>
						{#if canEdit && editing?.id === task.id}
							{@render taskForm()}
						{:else if canEdit}
							<div class="item-tools">
								<button
									type="button"
									class="btn small"
									disabled={busy}
									onclick={() => done(task)}
									data-testid="task-done"
								>
									{t.maintenance.done}<span class="visually-hidden">
										{fmt(t.maintenance.doneHidden, { title: task.title })}
									</span>
								</button>
								<button
									type="button"
									class="btn small"
									disabled={busy}
									onclick={() => openTask(task)}
									data-testid="task-edit"
								>
									{t.maintenance.editTask}<span class="visually-hidden"> {task.title}</span>
								</button>
								<button
									type="button"
									class="btn btn-ghost small"
									onclick={() => remove(task)}
									aria-label={fmt(t.maintenance.remove, { title: task.title })}
								>
									×
								</button>
							</div>
						{/if}
					</li>
				{/each}
			</ul>
		{:else if form !== 'new'}
			<p class="muted">{canEdit ? t.maintenance.emptyEditor : t.maintenance.empty}</p>
		{/if}
		{#if status}<p class="status" role="status">{status}</p>{/if}
		{#if canEdit}
			{#if form === 'new'}
				{@render taskForm()}
			{:else}
				<button type="button" class="btn small add-btn" onclick={openNew}>
					{t.maintenance.add}
				</button>
			{/if}
		{/if}

		{#if canEdit && sugg.suggestions.length}
			<h3 class="sugg-h">{t.maintenance.suggestions}</h3>
			<p class="muted hint">{t.maintenance.suggestionsHint}</p>
			<ul class="items" data-testid="suggestions">
				{#each sugg.suggestions as s (s.key)}
					<li data-testid="suggestion" data-source={s.source} data-kind={s.kind}>
						<div class="item-main">
							<span class="item-name">{s.title}</span>
							{#if s.kind === 'consumable'}
								<span class="muted">{t.maintenance.consumable}</span>
							{:else if s.every !== null && s.unit !== null}
								<span class="muted">{intervalText(s.every, s.unit)}</span>
							{/if}
						</div>
						{#if s.quote}
							<blockquote class="quote" data-testid="suggestion-quote">{s.quote}</blockquote>
						{/if}
						<p class="meta muted">
							{#if s.source === 'page' && s.document_id !== null && s.page_no !== null}
								<a href={viewerHref(s.document_id, s.page_no)} data-testid="suggestion-page">
									{fmt(t.maintenance.fromPage, { page: s.page_no })}
								</a>
							{:else if sugg.preset}
								{fmt(t.maintenance.fromPreset, { preset: sugg.preset.name.toLowerCase() })}
							{/if}
							{#if s.usage}
								· {fmt(t.maintenance.usage, { usage: s.usage })}
							{/if}
						</p>
						{#if s.kind === 'task' && s.every === null}
							<p class="meta muted">{t.maintenance.noCalendar}</p>
						{/if}
						{#if suggestionForm?.key === s.key}
							{@render taskForm()}
						{:else}
							<div class="item-tools">
								<button
									type="button"
									class="btn btn-primary small"
									disabled={busy}
									onclick={() => quickApprove(s)}
								>
									{t.maintenance.approve}<span class="visually-hidden">
										{fmt(t.maintenance.approveHidden, { title: s.title })}
									</span>
								</button>
								{#if s.kind === 'task'}
									<button
										type="button"
										class="btn small"
										disabled={busy}
										onclick={() => openEdit(s)}
									>
										{t.maintenance.edit}<span class="visually-hidden"> {s.title}</span>
									</button>
								{/if}
								<button
									type="button"
									class="btn btn-ghost small"
									disabled={busy}
									onclick={() => dismiss(s)}
								>
									{t.maintenance.dismiss}<span class="visually-hidden">
										{fmt(t.maintenance.dismissHidden, { title: s.title })}
									</span>
								</button>
							</div>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
		{#if sugg.preset && sugg.preset.pinned_pages.length && canEdit}
			<p class="muted hint" data-testid="preset-pins">
				{fmt(t.maintenance.pinHint, {
					preset: sugg.preset.name.toLowerCase(),
					pages: sugg.preset.pinned_pages.join(', ')
				})}
			</p>
		{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{/if}
</section>

<style>
	h2 {
		margin: 0;
	}

	.sugg-h {
		margin: 18px 0 2px;
	}

	.hint {
		margin: 4px 0 0;
		font-size: 13px;
	}

	.items {
		list-style: none;
		margin: 8px 0 0;
		padding: 0;
	}

	.items li {
		padding: 8px 0;
	}

	.items li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.item-main {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 6px;
	}

	.item-name {
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.meta {
		margin: 2px 0 0;
		font-size: 13px;
	}

	.overdue {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.quote {
		margin: 6px 0 0;
		padding: 6px 10px;
		border-left: 3px solid var(--mh-honey-line);
		background: var(--mh-bg);
		font-size: 13.5px;
		white-space: pre-line;
		overflow-wrap: anywhere;
	}

	.item-tools {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px;
		margin-top: 6px;
	}

	.pair {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 9rem), 1fr));
		column-gap: 12px;
	}

	.add {
		margin-top: 12px;
	}

	.add-btn {
		margin-top: 10px;
	}

	.status {
		margin: 8px 0 0;
		font-size: 13.5px;
	}

	.alert {
		margin-top: 10px;
	}
</style>
