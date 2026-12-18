export const TOKEN_KEY = "checkin_hub_token";

// Remove persistent credentials left by earlier clients.
localStorage.removeItem(TOKEN_KEY);

export async function api<T = any>(path: string, opts: RequestInit = {}): Promise<T> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...(opts.headers as Record<string, string> | undefined),
  };
  const token = sessionStorage.getItem(TOKEN_KEY);
  if (token) headers["Authorization"] = `Bearer ${token}`;
  const res = await fetch(path, { ...opts, headers, mode: "same-origin", redirect: "error" });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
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
