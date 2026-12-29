<script lang="ts">
	import { onDestroy } from 'svelte';
	import Icon from '#lib/components/Icon.svelte';
	import { t } from '#lib/i18n/index.ts';
	import { speechChunks, voiceFor } from '#lib/readaloud.ts';

	// Read-aloud: speaks the highlighted passage, or else the page's
	// text, in the page's language; pause/resume and stop. Hidden when the
	// browser has no speech synthesis.

	let {
		pageText,
		lang,
		resetKey
	}: {
		/** The current page's text (fetched on demand). */
		pageText: () => Promise<string>;
		/** The page's language (ISO 639-1), if known. */
		lang: string | null;
		/** Reading stops when this changes (another page or document). */
		resetKey: string;
	} = $props();

	const synth: SpeechSynthesis | null =
		typeof window !== 'undefined' && 'speechSynthesis' in window ? window.speechSynthesis : null;

	type Phase = 'idle' | 'loading' | 'speaking' | 'paused';
	let phase = $state<Phase>('idle');
	let error = $state('');
	/** The selection when the button was pressed (a tap can clear it). */
	let selected = '';
	let run = 0;

	function selection(): string {
		return window.getSelection()?.toString().trim() ?? '';
	}

	function stop() {
		run++;
		synth?.cancel();
		phase = 'idle';
	}

	async function read() {
		if (!synth) return;
		const mine = ++run;
		error = '';
		let text = selected || selection();
		selected = '';
		synth.cancel();
		if (!text) {
			phase = 'loading';
			try {
				text = await pageText();
			} catch {
				if (mine === run) {
					phase = 'idle';
					error = t.viewer.readAloudFailed;
				}
				return;
			}
			if (mine !== run) return;
		}
		const parts = speechChunks(text);
		if (!parts.length) {
			phase = 'idle';
			error = t.viewer.readAloudEmpty;
			return;
		}
		const voices = synth.getVoices?.() ?? [];
		const v = voiceFor(voices, lang);
		parts.forEach((part, i) => {
			const u = new SpeechSynthesisUtterance(part);
			if (lang) u.lang = lang;
			if (v >= 0) u.voice = voices[v];
			if (i === parts.length - 1) {
				u.onend = () => {
					if (mine === run) phase = 'idle';
				};
			}
			u.onerror = () => {
				if (mine === run) phase = 'idle';
			};
			synth.speak(u);
		});
		phase = 'speaking';
	}

	function togglePause() {
		if (!synth) return;
		if (phase === 'paused') {
			synth.resume();
			phase = 'speaking';
		} else if (phase === 'speaking') {
			synth.pause();
			phase = 'paused';
		}
	}

	$effect(() => {
		void resetKey;
		return () => {
			if (phase !== 'idle') stop();
		};
	});

	onDestroy(() => {
		if (phase !== 'idle') stop();
	});
</script>

{#if synth}
	<div class="read-aloud" data-testid="read-aloud">
		{#if phase === 'idle' || phase === 'loading'}
			<button
				type="button"
				class="btn small"
				onpointerdown={() => (selected = selection())}
				onclick={read}
				disabled={phase === 'loading'}
				title={t.viewer.readAloudHelp}
			>
				<Icon name="speaker" size={17} />
				{t.viewer.readAloud}
			</button>
		{:else}
			<button
				type="button"
				class="btn small"
				onclick={togglePause}
				aria-pressed={phase === 'paused'}
			>
				<Icon name={phase === 'paused' ? 'play' : 'pause'} size={17} />
				{phase === 'paused' ? t.viewer.readAloudResume : t.viewer.readAloudPause}
			</button>
			<button type="button" class="btn small" onclick={stop}>
				<Icon name="stop" size={17} />
				{t.viewer.readAloudStop}
			</button>
		{/if}
		<p class="visually-hidden" role="status">
			{phase === 'speaking' ? t.viewer.readAloudSpeaking : ''}
		</p>
		{#if error}<p class="muted err">{error}</p>{/if}
	</div>
{/if}

<style>
	.read-aloud {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		margin: 0 0 0.75rem;
	}

	.read-aloud .btn {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
	}

	.err {
		margin: 0;
		font-size: 0.9rem;
	}
</style>
