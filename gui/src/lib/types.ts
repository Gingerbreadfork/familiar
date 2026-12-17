export interface DeviceSnapshot {
	path: string;
	name: string;
	unitId: string;
	model: string;
	online: boolean;
	batteryPercent: number;
	batteryStatus: string;
	settings: Record<string, string>;
	configured: Record<string, string>;
	applyErrors: string[];
	lastApplied: number;
	reconnectMs: number;
}

export interface Snapshot {
	version: string;
	configPath: string;
	configError: string;
	conflicts: string[];
	/** The profile the daemon applies now; the window edits `default` only. */
	profile: string;
	profilePinned: boolean;
	devices: DeviceSnapshot[];
}

/** An action string, or a list of them written in the settings file. */
export type ActionValue = string | string[];

export type BindingView =
	| { kind: 'direct'; action: ActionValue }
	| { kind: 'gestures'; gestures: Record<string, ActionValue> };

export interface ThumbView {
	mode: string;
	speed: number;
	tap: ActionValue | null;
}

export interface ConfigView {
	path: string;
	buttons: Record<string, BindingView>;
	smooth: boolean;
	speed: number;
	thumb: ThumbView | null;
}

export interface Host {
	channel: number;
	paired: boolean;
	name: string;
}

export interface Hosts {
	current: number;
	hosts: Host[];
}
