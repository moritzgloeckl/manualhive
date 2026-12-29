<script lang="ts">
	import type { HTMLInputAttributes } from 'svelte/elements';

	let {
		id,
		label,
		value = $bindable(''),
		error = '',
		help = '',
		type = 'text',
		multiline = false,
		...rest
	}: {
		id: string;
		label: string;
		value?: string;
		error?: string;
		help?: string;
		type?: 'text' | 'password' | 'url' | 'date' | 'number' | 'email';
		multiline?: boolean;
	} & Omit<HTMLInputAttributes, 'value' | 'type' | 'id'> = $props();

	const describedBy = $derived(
		[help ? `${id}-help` : '', error ? `${id}-error` : ''].filter(Boolean).join(' ') || undefined
	);
</script>

<div class="field">
	<label for={id}>{label}</label>
	{#if multiline}
		<textarea
			{id}
			bind:value
			rows="4"
			aria-invalid={error ? true : undefined}
			aria-describedby={describedBy}></textarea>
	{:else}
		<input
			{id}
			{type}
			bind:value
			aria-invalid={error ? true : undefined}
			aria-describedby={describedBy}
			{...rest}
		/>
	{/if}
	{#if help}<span class="help" id="{id}-help">{help}</span>{/if}
	{#if error}<span class="field-error" id="{id}-error">{error}</span>{/if}
</div>
