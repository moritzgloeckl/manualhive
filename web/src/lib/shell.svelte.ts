import { api } from './api';
import type { Device, Location } from './api/types';
import { handleUnauthorized } from './errors';
import { roomList, type Room } from './home';
import { session } from './session.svelte';

/**
 * What the app shell shows around every page: rooms with device counts and
 * the Inbox count (editors). Refreshed after each navigation; failures keep
 * the last known values (the shell is a convenience, pages show errors).
 */
class Shell {
	locations = $state<Location[]>([]);
	devices = $state<Device[]>([]);
	inboxCount = $state<number | null>(null);
	loaded = $state(false);
	rooms: Room[] = $derived(roomList(this.locations, this.devices));
	private seq = 0;

	async refresh(): Promise<void> {
		if (!session.user) return;
		const mine = ++this.seq;
		const a = api();
		try {
			const [locations, devices, inbox] = await Promise.all([
				a.locations(),
				a.devices(),
				session.canEdit ? a.inbox({ limit: 1 }) : Promise.resolve(null)
			]);
			if (mine !== this.seq) return;
			this.locations = locations;
			this.devices = devices;
			this.inboxCount = inbox ? inbox.total : null;
			this.loaded = true;
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	clear() {
		this.seq++;
		this.locations = [];
		this.devices = [];
		this.inboxCount = null;
		this.loaded = false;
	}
}

export const shell = new Shell();
