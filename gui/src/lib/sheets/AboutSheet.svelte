<script lang="ts">
	import Sheet from './Sheet.svelte';
	import Switch from '../ui/Switch.svelte';
	import { api } from '../api';
	import { app } from '../state.svelte';

	/** Whether the last press of "Apply the settings file again" worked. */
	let applied = $state(false);

	async function apply() {
		applied = false;
		applied = await app.attempt(() => api.reload());
	}

	function ago(unix: number): string {
		if (!unix) return 'not yet';
		const s = Math.max(0, Math.floor(Date.now() / 1000) - unix);
		if (s < 60) return 'just now';
		if (s < 3600) return `${Math.floor(s / 60)} min ago`;
		return `${Math.floor(s / 3600)} h ago`;
	}
</script>

<Sheet
	title="Familiar"
	where="Looks after your mouse in the background. Settings live in a plain text file on this computer, and the mouse keeps working if the service stops."
>
	{#if app.snapshot}
		<dl class="group">
			<dt>Service</dt>
			<dd>familiard {app.snapshot.version}</dd>
			<dt>Settings file</dt>
			<dd><code>{app.snapshot.configPath}</code></dd>
			{#if app.device}
				<dt>Last applied</dt>
				<dd>
					{ago(app.device.lastApplied)}{#if app.device.reconnectMs}, {app.device.reconnectMs} ms after waking{/if}
				</dd>
			{/if}
		</dl>

		{#if app.snapshot.conflicts.length}
			<p class="warn">
				{app.snapshot.conflicts.join(' and ')}
				{app.snapshot.conflicts.length === 1 ? 'is' : 'are'} also running and may change your settings back. Quit
				{app.snapshot.conflicts.length === 1 ? 'it' : 'them'} to let Familiar look after the mouse.
			</p>
		{/if}

		<div>
			<button class="cap" onclick={apply}>Apply the settings file again</button>
		</div>
		{#if applied}
			<p class="quiet" role="status">Applied the settings file to the mouse.</p>
		{/if}
	{/if}

	{#if app.selfUpdates}
		<section class="group">
			<h2 class="section-title">Updates</h2>
			<Switch
				label="Look for updates"
				hint="Asks GitHub for the newest release when this window opens, and every few hours while it stays open."
				checked={app.checkUpdates}
				onchange={(on) => app.setCheckUpdates(on)}
			/>
			{#if app.update}
				<p>
					Familiar {app.update.version} is ready. Installing it asks for your password, since it goes through the
					package manager, then restarts Familiar.
				</p>
				<div>
					<button class="cap" disabled={app.updateProgress !== null} onclick={() => app.installUpdate()}>
						{#if app.updateProgress === null}
							Install {app.update.version}
						{:else if app.updateProgress < 1}
							Downloading, {Math.round(app.updateProgress * 100)}%
						{:else}
							Installing
						{/if}
					</button>
				</div>
			{:else}
				<div>
					<button class="cap" onclick={() => app.checkForUpdate(true)}>Check now</button>
				</div>
			{/if}
			{#if app.updateNote}
				<p class={app.updateNote.bad ? 'warn' : 'quiet'} role="status">{app.updateNote.text}</p>
			{/if}
			<p class="small">
				Each update is signed, and the signature is checked before it is installed.
			</p>
		</section>
	{/if}

	<section class="group">
		<h2 class="section-title">If something is stuck</h2>
		<p class="quiet">
			<code>familiar undivert</code> puts every button back as it came. <code>familiar diagnostics</code> writes a report
			you can read and attach to a bug report. It is never sent anywhere.
		</p>
	</section>

	<p class="small">
		{#if app.version}Familiar {app.version}.{/if}
		Free software under the MIT license. Not made by or affiliated with Logitech.
	</p>
</Sheet>

<style>
	dl {
		grid-template-columns: max-content 1fr;
		gap: 0.5rem 1.25rem;
		margin: 0;
	}

	dt {
		color: var(--muted);
	}

	dd {
		margin: 0;
		min-width: 0;
	}

	code {
		font-size: 0.9em;
		overflow-wrap: anywhere;
		user-select: text;
	}

	.warn {
		color: var(--danger);
	}

	.quiet,
	.small {
		color: var(--muted);
	}

	.small {
		font-size: var(--t-sm);
	}
</style>
