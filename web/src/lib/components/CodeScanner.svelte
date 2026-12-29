<script lang="ts">
	// Live camera code reading for the manual finder, loaded only
	// when the user asks for it. Uses the browser's BarcodeDetector; the
	// parent only offers it when `createDetector` found one.
	import { onDestroy, onMount } from 'svelte';
	import { createDetector, readCode } from '#lib/finder.ts';
	import { t } from '#lib/i18n/index.ts';

	let {
		oncode,
		onerror
	}: {
		oncode: (code: string) => void;
		onerror: (message: string) => void;
	} = $props();

	let video = $state<HTMLVideoElement>();
	let stream: MediaStream | null = null;
	let timer: ReturnType<typeof setTimeout> | null = null;
	let stopped = false;

	function stop() {
		stopped = true;
		if (timer) clearTimeout(timer);
		timer = null;
		for (const track of stream?.getTracks() ?? []) track.stop();
		stream = null;
		if (video) video.srcObject = null;
	}

	onMount(async () => {
		const detector = await createDetector();
		if (!detector) {
			onerror(t.finder.scanUnsupported);
			return;
		}
		try {
			stream = await navigator.mediaDevices.getUserMedia({
				video: { facingMode: { ideal: 'environment' } },
				audio: false
			});
		} catch (e) {
			const name = e instanceof DOMException ? e.name : '';
			onerror(
				name === 'NotAllowedError' || name === 'SecurityError'
					? t.finder.cameraDenied
					: t.finder.scanUnsupported
			);
			return;
		}
		if (stopped || !video) {
			stop();
			return;
		}
		video.srcObject = stream;
		await video.play().catch(() => {});
		const tick = async () => {
			if (stopped || !video) return;
			if (video.readyState >= 2) {
				const code = await readCode(detector, video);
				if (code && !stopped) {
					stop();
					oncode(code);
					return;
				}
			}
			timer = setTimeout(() => void tick(), 300);
		};
		void tick();
	});

	onDestroy(stop);
</script>

<div class="scanner">
	<video bind:this={video} playsinline muted aria-label={t.finder.scanning}></video>
	<p class="muted" role="status">{t.finder.scanning}</p>
</div>

<style>
	.scanner video {
		display: block;
		width: 100%;
		max-width: 28rem;
		aspect-ratio: 4 / 3;
		object-fit: cover;
		background: var(--mh-text);
		border-radius: 10px;
	}
</style>
