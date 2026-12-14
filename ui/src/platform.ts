// Only the privileged WebKitGTK bridge sets this. The host validates each command.
export const LINUX = globalThis.window?.chrome?.webview?.platform === 'linux';
