import type { UpdateStatus } from './types';

declare const __NOCAP_WEB_VERSION__: string;

const webVersion = typeof __NOCAP_WEB_VERSION__ === 'string' ? __NOCAP_WEB_VERSION__ : '';

// Older servers also offered source commits to packaged Mac apps.
export function normalizeUpdateStatus(status: UpdateStatus): UpdateStatus {
  return status.install_mode === 'app_bundle' && status.update_kind === 'commit'
    ? { ...status, update_available: false, update_kind: null }
    : status;
}

// An independent server can still be finishing work on the preceding build.
export function displayBuild(server?: string, bundled = webVersion) {
  const version = bundled || server;
  return {
    version,
    // Everything before 1.0 is a beta.
    beta: /^0\.|^[^-+]+-beta(?:[.+]|$)/.test(version ?? ''),
    mismatch: Boolean(server && bundled && server !== bundled),
  };
}
