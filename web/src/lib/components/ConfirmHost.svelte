<script lang="ts">
	import { confirmState } from '#lib/confirm.svelte.ts';
	import { t } from '#lib/i18n/index.ts';

	let dialog = $state<HTMLDialogElement>();
	let opener: HTMLElement | null = null;

	$effect(() => {
		if (!dialog) return;
		if (confirmState.message !== null && !dialog.open) {
			opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
			dialog.showModal();
		} else if (confirmState.message === null && dialog.open) {
			dialog.close();
		}
	});

	function answer(ok: boolean) {
		confirmState.answer(ok);
		dialog?.close();
		opener?.focus();
		opener = null;
	}
</script>

<dialog
	bind:this={dialog}
	class="confirm card"
	aria-labelledby="confirm-title"
	aria-describedby="confirm-message"
	oncancel={(e) => {
		e.preventDefault();
		answer(false);
	}}
>
	<h2 id="confirm-title">{t.confirm.title}</h2>
	<p id="confirm-message">{confirmState.message ?? ''}</p>
	<div class="actions">
		<!-- The safe choice comes first and gets the initial focus. -->
		<!-- svelte-ignore a11y_autofocus -->
		<button type="button" class="btn" autofocus onclick={() => answer(false)}>
			{t.confirm.no}
		</button>
		<button type="button" class="btn danger" onclick={() => answer(true)}>
			{confirmState.action || t.confirm.yes}
		</button>
	</div>
</dialog>

<style>
	.confirm {
		max-width: min(28rem, calc(100vw - 2rem));
		color: var(--mh-text);
	}

	.confirm::backdrop {
		background: rgb(0 0 0 / 45%);
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: 0.75rem;
	}
</style>
