import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

/**
 * The updater lives in Rust (`src-tauri/src/updates.rs`): one check per launch for the whole
 * app, because every clock is a separate webview and a check started from here would run
 * once per window. These calls only read and trigger that single check.
 */
export type UpdateState =
  | 'idle'
  | 'checking'
  | 'current'
  /** Found, but `update_mode = check`: it waits for the user to install it. */
  | 'available'
  | 'downloading'
  | 'installing'
  | 'restarting'
  | 'error'
  /** Debug builds: the panel draws nothing. */
  | 'disabled';

export interface UpdateStatus {
  state: UpdateState;
  /** The release being fetched, when there is one. */
  version?: string;
  /** Download progress in percent, when the server reports a content length. */
  progress?: number;
  message?: string;
}

const STATUS_EVENT = 'updates://status';

/** The last known status, so a panel opened after the check can still show it. */
export function updatesStatus(): Promise<UpdateStatus | null> {
  return invoke<UpdateStatus | null>('update_status');
}

/**
 * Asks for a check. In `auto` mode a found update installs itself; in `check`/`never` mode
 * it is only offered, and `installUpdate` is what applies it.
 */
export function checkForUpdates(): Promise<void> {
  return invoke('check_updates');
}

/** Installs the offered update: download, install, restart — regardless of the mode. */
export function installUpdate(): Promise<void> {
  return invoke('install_update');
}

export function listenUpdates(onStatus: (status: UpdateStatus) => void): Promise<() => void> {
  return listen<UpdateStatus>(STATUS_EVENT, (event) => onStatus(event.payload));
}
