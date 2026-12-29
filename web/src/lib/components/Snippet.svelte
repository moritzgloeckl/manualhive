<script lang="ts">
	import type { Snippet as SnippetData } from '#lib/api/types.ts';
	import { segments } from '#lib/highlight.ts';
	import { cleanText } from '#lib/titles.ts';

	let { snippet }: { snippet: SnippetData } = $props();
	// Text is interpolated (escaped), never rendered as HTML.
	// Odd characters (control codes, soft hyphens) are dropped per segment,
	// after highlighting, so the highlight offsets stay right.
	const parts = $derived(
		segments(snippet.text, snippet.highlights).map((p) => ({ ...p, text: cleanText(p.text) }))
	);
</script>

<!-- The server marks cut text with "…" itself (none when the whole page fits). -->
<span class="snippet">
	{#each parts as part, i (i)}{#if part.mark}<mark>{part.text}</mark>{:else}{part.text}{/if}{/each}
</span>

<style>
	.snippet {
		display: block;
		margin-top: 0.25rem;
	}
</style>
