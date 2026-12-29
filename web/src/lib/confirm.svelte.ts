/** The pending confirmation (shown by ConfirmHost in the root layout). */
class ConfirmState {
	message = $state<string | null>(null);
	action = $state('');
	#resolve: ((ok: boolean) => void) | null = null;

	/** Asks the user; resolves true when they confirm. */
	ask(message: string, action: string): Promise<boolean> {
		this.#resolve?.(false);
		this.message = message;
		this.action = action;
		return new Promise((resolve) => {
			this.#resolve = resolve;
		});
	}

	answer(ok: boolean) {
		const r = this.#resolve;
		this.#resolve = null;
		this.message = null;
		r?.(ok);
	}
}

export const confirmState = new ConfirmState();

/** Shows the confirmation dialog for a destructive action. */
export function confirmDestructive(message: string, action: string): Promise<boolean> {
	return confirmState.ask(message, action);
}
