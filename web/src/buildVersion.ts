declare const __NOCAP_WEB_VERSION__: string;

const webVersion = typeof __NOCAP_WEB_VERSION__ === 'string' ? __NOCAP_WEB_VERSION__ : '';

// An independent server can still be finishing work on the preceding build.
export function displayBuild(server?: string, bundled = webVersion) {
  const version = bundled || server;
  return {
    version,
    beta: /^[^-+]+-beta(?:[.+]|$)/.test(version ?? ''),
    mismatch: Boolean(server && bundled && server !== bundled),
  };
}
