import { useLayoutEffect, useRef, useState } from 'react';
import { api } from '../api';
import type { PickFolderResponse } from '../types';

export function folderPickerBusy(error: unknown): boolean {
  return /^(?:picker_)?busy$/i.test((error instanceof Error ? error.message : String(error)).trim());
}

export async function pickWorkspaceFolder(
  opts: { initialCwd?: string; prompt?: string } = {},
  host: Pick<Window, '__nocapNativePickFolder' | 'webkit'> | undefined = typeof window !== 'undefined' ? window : undefined,
  fallback: (body?: { initial_cwd?: string; prompt?: string }) => Promise<PickFolderResponse> = api.pickHarnessFolder,
): Promise<PickFolderResponse> {
  const native = host?.__nocapNativePickFolder ? host.webkit?.messageHandlers?.nocapPickFolder : undefined;
  if (native?.postMessage) {
    try {
      const res = await native.postMessage({ initialCwd: opts.initialCwd, prompt: opts.prompt });
      const picked = typeof res?.picked === 'string' ? res.picked.trim() : '';
      return res?.cancelled || !picked ? { picked: null, cancelled: true } : { picked, cancelled: false };
    } catch (error) {
      // A running older shell can still have a stuck picker after the web UI updates.
      // Never reopen a cancelled dialog or bypass a denied bridge request.
      if (!folderPickerBusy(error)) throw error;
    }
  }
  return fallback({ initial_cwd: opts.initialCwd, prompt: opts.prompt });
}

// A delayed response belongs to the form that opened the dialog, never to a new project or bot.
export function useWorkspaceFolderPicker(owner: unknown) {
  const pending = useRef<AbortController | null>(null);
  const [pickingFolder, setPicking] = useState(false);
  useLayoutEffect(() => {
    setPicking(false);
    return () => {
      pending.current?.abort();
      pending.current = null;
    };
  }, [owner]);

  async function pickFolder(opts: { initialCwd?: string; prompt?: string }): Promise<PickFolderResponse> {
    const cancelled = { picked: null, cancelled: true };
    if (!owner || pending.current) return cancelled;
    const ctrl = new AbortController();
    pending.current = ctrl;
    setPicking(true);
    try {
      const result = await pickWorkspaceFolder(opts, window, body => api.pickHarnessFolder(body, ctrl.signal));
      return ctrl.signal.aborted ? cancelled : result;
    } catch (error) {
      if (ctrl.signal.aborted) return cancelled;
      throw error;
    } finally {
      if (pending.current === ctrl) {
        pending.current = null;
        setPicking(false);
      }
    }
  }
  return { pickingFolder, pickFolder };
}
