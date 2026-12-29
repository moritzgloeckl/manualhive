<script lang="ts">
	import Icon from '#lib/components/Icon.svelte';
	import { fmt, t } from '#lib/i18n/index.ts';

	// "Write to NFC tag": writes the sticker's /go/<code> address as
	// an NDEF URL record with Web NFC (Chrome on Android). Elsewhere the
	// address is offered for copying into a tag-writer app.

	let { url }: { url: string } = $props();

	interface NdefWriter {
		write(message: { records: { recordType: string; data: string }[] }): Promise<void>;
	}
	type NdefCtor = new () => NdefWriter;

	const Ndef: NdefCtor | null =
		typeof window !== 'undefined' && 'NDEFReader' in window
			? (window as unknown as { NDEFReader: NdefCtor }).NDEFReader
			: null;

	type Phase = 'idle' | 'waiting' | 'done' | 'error';
	let phase = $state<Phase>('idle');
	let message = $state('');
	let copied = $state(false);

	async function write() {
		if (!Ndef) return;
		phase = 'waiting';
		message = '';
		try {
			await new Ndef().write({ records: [{ recordType: 'url', data: url }] });
			phase = 'done';
		} catch (e) {
			phase = 'error';
			const name = e instanceof DOMException ? e.name : '';
			message =
				name === 'NotAllowedError'
					? t.nfc.denied
					: name === 'NotSupportedError'
						? t.nfc.unsupportedTag
						: t.nfc.failed;
		}
	}

	async function copy() {
		copied = false;
		try {
			await navigator.clipboard.writeText(url);
			copied = true;
		} catch {
			// The field below can still be copied by hand.
			(document.getElementById('nfc-url') as HTMLInputElement | null)?.select();
		}
	}
</script>

<div class="nfc" data-testid="nfc">
	<h3>{t.nfc.title}</h3>
	{#if Ndef}
		<p class="muted help">{t.nfc.help}</p>
		<button
			type="button"
			class="btn"
			onclick={write}
			disabled={phase === 'waiting'}
			data-testid="nfc-write"
		>
			<Icon name="nfc" size={18} />
			{t.nfc.write}
		</button>
		<p role="status" class="status" data-testid="nfc-status">
			{#if phase === 'waiting'}{t.nfc.waiting}{:else if phase === 'done'}{t.nfc.done}{/if}
		</p>
		{#if phase === 'error'}<p class="alert" role="alert">{message}</p>{/if}
	{:else}
		<p class="muted help" data-testid="nfc-unsupported">{t.nfc.unsupported}</p>
	{/if}
	<div class="copy">
		<label class="visually-hidden" for="nfc-url">{t.nfc.address}</label>
		<input
			id="nfc-url"
			type="text"
			readonly
			value={url}
			onfocus={(e) => e.currentTarget.select()}
		/>
		<button type="button" class="btn small" onclick={copy}>{t.nfc.copy}</button>
	</div>
	<p role="status" class="status">{copied ? fmt(t.nfc.copied, { url }) : ''}</p>
</div>

<style>
	.nfc {
		margin-top: 1.25rem;
		padding-top: 1rem;
		border-top: 1px solid var(--mh-line);
	}

	h3 {
		margin: 0 0 0.4rem;
		font-size: 1.05rem;
	}

	.help {
		margin: 0 0 0.75rem;
		font-size: 0.95rem;
	}

	.btn {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
	}

	.copy {
		display: flex;
		gap: 0.5rem;
		margin-top: 0.75rem;
		min-width: 0;
	}

	.copy input {
		flex: 1;
		min-width: 0;
		font-family: var(--mh-mono);
	}

	.status {
		margin: 0.4rem 0 0;
		min-height: 1.2em;
		font-size: 0.95rem;
	}
</style>
