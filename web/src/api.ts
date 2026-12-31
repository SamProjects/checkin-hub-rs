const TOKEN_KEY = "checkin_hub_token";
export const REMEMBERED_TOKEN_KEY = "checkin_hub_remembered_token";
export const SESSION_EXPIRED_EVENT = "checkin-hub-session-expired";

// Remove persistent credentials left by earlier clients.
localStorage.removeItem(TOKEN_KEY);

export function getAuthToken() {
  for (const [storage, key] of [[sessionStorage, TOKEN_KEY], [localStorage, REMEMBERED_TOKEN_KEY]] as const) {
    const token = storage.getItem(key);
    if (token === null) continue;
    if (/^[!-~]+$/.test(token)) return token;
    storage.removeItem(key);
  }
  return null;
}

export function hasRememberedLogin() {
  return sessionStorage.getItem(TOKEN_KEY) === null && localStorage.getItem(REMEMBERED_TOKEN_KEY) !== null;
}

export function clearAuthToken() {
  sessionStorage.removeItem(TOKEN_KEY);
  localStorage.removeItem(REMEMBERED_TOKEN_KEY);
}

export function storeAuthToken(token: string, remember: boolean) {
  if (remember) {
    sessionStorage.removeItem(TOKEN_KEY);
    localStorage.setItem(REMEMBERED_TOKEN_KEY, token);
  } else {
    localStorage.removeItem(REMEMBERED_TOKEN_KEY);
    sessionStorage.setItem(TOKEN_KEY, token);
  }
}

export async function api<T = any>(path: string, opts: RequestInit = {}): Promise<T> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...(opts.headers as Record<string, string> | undefined),
  };
  const token = getAuthToken();
  if (token) headers["Authorization"] = `Bearer ${token}`;
  const res = await fetch(path, { ...opts, headers, mode: "same-origin", redirect: "error" });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    if (res.status === 401 && token && getAuthToken() === token) {
      clearAuthToken();
      window.dispatchEvent(new Event(SESSION_EXPIRED_EVENT));
    }
    const err: any = new Error(data.error || `HTTP ${res.status}`);
    err.status = res.status;
    throw err;
  }
  return data as T;
}

export function fmtMs(ms: number | null | undefined): string {
  if (ms == null) return "-";
  return ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${Math.round(ms)}ms`;
}

export function fmtJitter(secs: number, unit?: string): string {
  if (!secs || secs <= 0) return "无";
  if (unit === "h" && secs % 3600 === 0) return `0–${secs / 3600}h`;
  if (unit === "m" && secs % 60 === 0) return `0–${secs / 60}m`;
  return `0–${secs}s`;
}

export function applyTheme(mode: string) {
  const root = document.documentElement;
  const meta = document.querySelector('meta[name="color-scheme"]') as HTMLMetaElement | null;
  if (mode === "light" || mode === "dark") {
    root.setAttribute("data-theme", mode);
    if (meta) meta.content = mode;
    localStorage.setItem("checkin_theme", mode);
  } else {
    root.removeAttribute("data-theme");
    if (meta) meta.content = "light dark";
    localStorage.removeItem("checkin_theme");
  }
}
