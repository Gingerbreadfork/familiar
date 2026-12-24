<script lang="ts" module>
	// The strength to restore when tapping back is switched on again.
	let lastStrength = '60';
</script>

<script lang="ts">
	import BindingEditor from './BindingEditor.svelte';
	import Sheet from './Sheet.svelte';
	import Scale from '../ui/Scale.svelte';
	import Switch from '../ui/Switch.svelte';
	import { waveformName } from '../actions';
	import { api } from '../api';
	import { app } from '../state.svelte';

	let s = $derived(app.device?.settings ?? {});
	let offline = $derived(!app.ready);
	let on = $derived(s.haptic !== undefined && s.haptic !== '0');
	let playing = $state<string | null>(null);

	/** How hard a press the mouse ships with, in its own units. */
	const FORCE = 4630;

	function pressNeeded(n: number): string {
		if (n === FORCE) return 'As it comes';
		const pct = Math.abs(((n - FORCE) / FORCE) * 100);
		const shown = pct < 10 ? pct.toFixed(1) : Math.round(pct);
		return n > FORCE ? `${shown}% firmer` : `${shown}% lighter`;
	}

	async function play(w: string) {
		const path = app.device?.path;
		if (!path) return;
		playing = w;
		await app.attempt(() => api.playHaptic(path, w), 'haptic');
		setTimeout(() => (playing = playing === w ? null : playing), 600);
	}
</script>

<Sheet id="haptic" onMouse>
	<section class="group">
		<h2 class="section-title">Pressing it</h2>
		<BindingEditor button="haptic" part="haptic" />
	</section>

	<section class="group">
		<h2 class="section-title">How it feels</h2>
		<Switch
			label="Tap back"
			hint="The panel answers a press, and buttons or scripts can make it tap."
			checked={on}
			disabled={offline}
			onchange={(v) => {
				if (!v && on) lastStrength = String(s.haptic);
				app.setting('haptic', v ? lastStrength : '0', 'haptic');
			}}
		/>
		{#if on}
			<Scale
				label="Strength"
				min={1}
				max={100}
				value={Number(s.haptic)}
				disabled={offline}
				ends={['Faint', 'Strong']}
				format={(n) => `${n}%`}
				oncommit={(n) => app.setting('haptic', String(n), 'haptic')}
			/>
		{/if}
		<Scale
			label="Press needed"
			min={3704}
			max={6158}
			step={2}
			value={Number(s.force ?? FORCE)}
			disabled={offline}
			ends={['Light touch', 'Firm press']}
			format={pressNeeded}
			oncommit={(n) => app.setting('force', String(n), 'haptic')}
		/>
	</section>

	<section class="group">
		<h2 class="section-title">Patterns</h2>
		<p class="hint">Press one to feel it under your thumb.</p>
		<div class="waves">
			{#each app.waveforms as w (w)}
				<button class={['cap', 'small', playing === w && 'playing']} disabled={offline || !on} onclick={() => play(w)}>
					{waveformName(w)}
				</button>
			{/each}
		</div>
	</section>
</Sheet>

<style>
	.hint {
		color: var(--muted);
		font-size: var(--t-sm);
		margin-top: -0.6rem;
	}

	.waves {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
	}

	.playing {
		box-shadow: var(--press);
		transform: translateY(1px);
	}
</style>
