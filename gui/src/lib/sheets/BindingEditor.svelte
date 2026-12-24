<script lang="ts" module>
	import type { ActionValue, BindingView } from '../types';

	/** Each button's last single action and last set of several gestures, to bring back when asked. */
	const kept = new Map<string, BindingView>();
	/** Diagonal swipes removed with their switch, by button, to put back with it. */
	const keptDiagonals = new Map<string, Record<string, ActionValue>>();
</script>

<script lang="ts">
	import ActionPicker from '../ActionPicker.svelte';
	import Switch from '../ui/Switch.svelte';
	import { DIAGONALS, GESTURES, NORMALLY, summarize, type ButtonId } from '../actions';
	import { app } from '../state.svelte';

	interface Props {
		button: ButtonId;
		/** The part to ripple on the drawing when a change lands. */
		part: string;
	}

	let { button, part }: Props = $props();

	type Mode = 'normal' | 'one' | 'gestures' | 'toggle';

	// Compared as text, so a refresh that changes nothing keeps choices not yet saved.
	let saved = $derived(JSON.stringify(app.config?.buttons[button] ?? null));
	let binding = $derived(JSON.parse(saved) as BindingView | null);
	let gestures = $derived<Record<string, ActionValue>>(binding?.kind === 'gestures' ? binding.gestures : {});
	let savedMode = $derived(modeOf(binding));
	// A mode picked but not saved yet, while it still needs an action.
	let mode = $derived(savedMode);
	let showDiagonals = $state(false);
	let diagonals = $derived(showDiagonals || DIAGONALS.some((d) => d.key in gestures));
	const slot = (which: 'single' | 'gestures') => `${button}:${which}`;

	function modeOf(b: BindingView | null): Mode {
		if (!b) return 'normal';
		if (b.kind === 'direct') return 'one';
		return b.gestures.toggle ? 'toggle' : 'gestures';
	}

	/** The action a setup is mostly about, to carry into another mode. */
	function mainAction(b: BindingView | null): ActionValue | null {
		if (!b) return null;
		if (b.kind === 'direct') return b.action;
		return b.gestures.toggle ?? b.gestures.tap ?? b.gestures.hold ?? null;
	}

	function save(next: BindingView | null) {
		app.setButton(button, next, part);
	}

	/** Whether a setup holds gestures that one action cannot stand for. */
	function several(b: BindingView | null): boolean {
		if (b?.kind !== 'gestures') return false;
		const keys = Object.keys(b.gestures);
		// A hold that slows the pointer is what one such action becomes as a gesture.
		if (keys.length === 1 && keys[0] === 'hold' && lasts(b.gestures.hold)) return false;
		return keys.some((k) => k !== 'tap' && k !== 'toggle');
	}

	function pickMode(m: Mode) {
		if (m === mode) return;
		const does = mainAction(binding);
		if (several(binding)) kept.set(slot('gestures'), binding!);
		// Gestures cut down to a click by hand are not wanted back.
		else if (savedMode === 'gestures') kept.delete(slot('gestures'));
		if (binding && !several(binding) && does && does !== 'none') kept.set(slot('single'), binding);
		mode = m;
		if (m === savedMode) return;
		if (m === 'normal') return save(null);
		const set = kept.get(slot('gestures'));
		if (m === 'gestures' && set) return save(set);
		// Several gestures give way only to an action picked before, or one chosen now.
		const from = binding && !several(binding) ? binding : (kept.get(slot('single')) ?? null);
		const action = mainAction(from);
		if (!action || action === 'none') return;
		if (m === 'one') save({ kind: 'direct', action });
		// Slowing the pointer lasts while the button is down, so it goes to the hold.
		else if (m === 'gestures') save({ kind: 'gestures', gestures: { [lasts(action) ? 'hold' : 'tap']: action } });
		// A toggle holds the action down, so a single press becomes a held key.
		else save({ kind: 'gestures', gestures: { toggle: held(action) } });
	}

	/** Whether an action only makes sense while the button stays down. */
	function lasts(action: ActionValue): boolean {
		return [action].flat().some((a) => a.startsWith('dpi-shift:'));
	}

	function held(action: ActionValue): ActionValue {
		const one = (a: string) => a.replace(/^press:/, 'key:');
		return Array.isArray(action) ? action.map(one) : one(action);
	}

	function setGesture(key: string, action: string) {
		const next = { ...gestures };
		delete next.toggle;
		if (action === 'none') delete next[key];
		else next[key] = action;
		save({ kind: 'gestures', gestures: next });
	}

	function setDiagonals(on: boolean) {
		showDiagonals = on;
		const set = DIAGONALS.filter((d) => d.key in gestures);
		const gone = keptDiagonals.get(button);
		if (!on && set.length) {
			const next = { ...gestures };
			for (const d of set) delete next[d.key];
			keptDiagonals.set(button, Object.fromEntries(set.map((d) => [d.key, gestures[d.key]])));
			save({ kind: 'gestures', gestures: next });
		} else if (on && gone) {
			const back = app.setButton(button, { kind: 'gestures', gestures: { ...gone, ...gestures } }, part);
			// Switched off again meanwhile, they have been remembered afresh.
			back.then((saved) => saved && keptDiagonals.get(button) === gone && keptDiagonals.delete(button));
		}
	}

	let MODES = $derived<{ id: Mode; label: string; hint: string }[]>([
		{ id: 'normal', label: 'As it comes', hint: NORMALLY[button] },
		{ id: 'one', label: 'One action', hint: 'The same thing every time you press it.' },
		{ id: 'gestures', label: 'Gestures', hint: 'Different actions for a click, a hold, or a hold and swipe.' },
		{ id: 'toggle', label: 'Toggle', hint: 'Click once to hold the action down, click again to let go.' }
	]);
</script>

<fieldset class="modes">
	<legend class="sr">What it does</legend>
	{#each MODES as m (m.id)}
		<label class={['mode', mode === m.id && 'on']}>
			<input type="radio" name={`mode-${button}`} value={m.id} checked={mode === m.id} onchange={() => pickMode(m.id)} />
			<span class="pip" aria-hidden="true"></span>
			<span class="words">
				<span class="name">{m.label}</span>
				<span class="hint">{m.hint}</span>
			</span>
		</label>
	{/each}
</fieldset>

{#if mode !== savedMode}
	<p class="pending" role="status">
		Not saved yet. Choose an action to use this. Until then it keeps doing what it did: {summarize(binding, button)}.
	</p>
{/if}

{#if mode === 'one'}
	<div class="edit">
		<ActionPicker
			label="Action"
			placeholder="Choose an action"
			holdable
			value={binding?.kind === 'direct' ? binding.action : null}
			onchange={(action) => save({ kind: 'direct', action })}
		/>
	</div>
{:else if mode === 'toggle'}
	<div class="edit">
		<ActionPicker
			label="Action to hold"
			placeholder="Choose an action"
			needed
			value={gestures.toggle ?? null}
			onchange={(action) => save({ kind: 'gestures', gestures: { toggle: action } })}
		/>
	</div>
{:else if mode === 'gestures'}
	<div class="edit rows">
		{#each GESTURES as g (g.key)}
			<div class="row">
				<span class="gesture">{g.label}</span>
				<ActionPicker
					label={g.label}
					holdable={g.key === 'hold'}
					momentary={g.key !== 'hold'}
					value={gestures[g.key] ?? null}
					onchange={(a) => setGesture(g.key, a)}
				/>
			</div>
		{/each}
		<Switch label="Diagonal swipes too" checked={diagonals} onchange={setDiagonals} />
		{#if diagonals}
			{#each DIAGONALS as g (g.key)}
				<div class="row">
					<span class="gesture">{g.label}</span>
					<ActionPicker label={g.label} momentary value={gestures[g.key] ?? null} onchange={(a) => setGesture(g.key, a)} />
				</div>
			{/each}
		{/if}
	</div>
{/if}

<style>
	fieldset {
		border: 0;
		margin: 0;
		padding: 3px;
		display: grid;
		gap: 2px;
		border-radius: 10px;
		background: var(--shell);
		box-shadow: var(--press);
	}

	.mode {
		position: relative;
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 0.7rem;
		align-items: start;
		padding: 0.55rem 0.7rem;
		border-radius: 8px;
		cursor: pointer;
	}

	.mode.on {
		background: var(--raised);
		box-shadow: var(--shadow);
	}

	.mode:has(input:focus-visible) {
		outline: 2px solid var(--ink);
		outline-offset: 1px;
	}

	input {
		position: absolute;
		opacity: 0;
		pointer-events: none;
	}

	/* An indicator light: dark when off, lit when chosen. */
	.pip {
		width: 9px;
		height: 9px;
		margin-top: 0.4rem;
		border-radius: 50%;
		background: var(--line-strong);
		transition:
			background 0.2s,
			box-shadow 0.2s;
	}

	.on .pip {
		background: var(--led);
		box-shadow: 0 0 6px var(--led-glow);
	}

	.words {
		display: grid;
		gap: 0.05rem;
	}

	.name {
		font-weight: 500;
	}

	.hint {
		font-size: var(--t-sm);
		color: var(--muted);
	}

	.pending {
		font-size: var(--t-sm);
		color: var(--muted);
		border-left: 3px solid var(--line-strong);
		padding: 0.15rem 0 0.15rem 0.7rem;
	}

	.edit {
		display: grid;
		gap: 0.8rem;
	}

	.row {
		display: grid;
		gap: 0.3rem;
	}

	.gesture {
		font-size: var(--t-sm);
		color: var(--muted);
	}
</style>
