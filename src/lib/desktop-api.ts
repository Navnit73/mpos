// Bridge between the unchanged frontend (`fetch('/api/..')`, axios) and the Rust backend.
// Every `/api/*` request becomes one Tauri command (`api_call`); the Rust router answers with the same
// status codes and JSON bodies the old Next.js routes produced.
import axios, { AxiosError, type AxiosAdapter, type InternalAxiosRequestConfig } from "axios";

const TOKEN_KEY = "mpos_session_token";
export const SESSION_EVENT = "mpos-session-changed";

export const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

// Browser test harness only: the dev HTTP server in src-tauri (`--features devserver`).
// Set NEXT_PUBLIC_DEV_BACKEND at build time, or localStorage.mpos_dev_backend at runtime. Never set in the shipped app.
const nativeFetch: typeof fetch | undefined = typeof window !== "undefined" ? window.fetch.bind(window) : undefined;
function devBackend(): string | null {
  if (typeof window === "undefined" || isTauri()) return null;
  try {
    return window.localStorage.getItem("mpos_dev_backend") || process.env.NEXT_PUBLIC_DEV_BACKEND || null;
  } catch {
    return process.env.NEXT_PUBLIC_DEV_BACKEND || null;
  }
}

export function getToken(): string | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

/** Persisting the token is what keeps the user signed in across app restarts. */
export function setToken(token: string | null) {
  try {
    if (token) window.localStorage.setItem(TOKEN_KEY, token);
    else window.localStorage.removeItem(TOKEN_KEY);
  } catch {
    // storage unavailable: session lasts until the window closes
  }
  window.dispatchEvent(new Event(SESSION_EVENT));
}

export interface ApiEnvelope {
  status: number;
  body: any;
  binary?: { data_base64: string; content_type: string; filename: string } | null;
}

export async function apiCall(method: string, url: string, body?: unknown): Promise<ApiEnvelope> {
  const u = new URL(url, "http://local");
  const path = u.pathname.replace(/\/+$/, "") || "/";
  const query: Record<string, string> = {};
  u.searchParams.forEach((v, k) => (query[k] = v));
  const token = getToken();
  const payload = { method: method.toUpperCase(), path, query, body: body === undefined ? null : body, token };
  const dev = devBackend();
  let env: ApiEnvelope;
  if (dev && nativeFetch) {
    const r = await nativeFetch(`${dev}/api_call`, { method: "POST", body: JSON.stringify(payload) });
    env = await r.json();
  } else {
    const { invoke } = await import("@tauri-apps/api/core");
    env = await invoke<ApiEnvelope>("api_call", payload);
  }
  // A stale token (password changed elsewhere, data restored): drop it so the UI falls back to the login page.
  if (env.status === 401 && token && !path.startsWith("/api/auth/")) setToken(null);
  return env;
}

function binaryToBlob(b: NonNullable<ApiEnvelope["binary"]>): Blob {
  const raw = atob(b.data_base64);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return new Blob([bytes], { type: b.content_type });
}

function toResponse(env: ApiEnvelope): Response {
  if (env.binary) {
    return new Response(binaryToBlob(env.binary), {
      status: env.status,
      headers: {
        "content-type": env.binary.content_type,
        "content-disposition": `attachment; filename="${env.binary.filename}"`,
      },
    });
  }
  return new Response(JSON.stringify(env.body ?? null), {
    status: env.status,
    headers: { "content-type": "application/json" },
  });
}

function parseBody(body: unknown): unknown {
  if (typeof body !== "string") return body ?? undefined;
  try {
    return JSON.parse(body);
  } catch {
    return body;
  }
}

let installed = false;

/** Routes `/api/*` through the Rust backend; every other request keeps the browser's normal behaviour. */
export function installDesktopApi() {
  if (installed || typeof window === "undefined" || (!isTauri() && !devBackend())) return;
  installed = true;

  const originalFetch = window.fetch.bind(window);
  window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const raw = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
    const rel = raw.startsWith(window.location.origin) ? raw.slice(window.location.origin.length) : raw;
    if (!rel.startsWith("/api/") && rel !== "/api") return originalFetch(input, init);
    const method = init?.method ?? (typeof input === "object" && "method" in input ? input.method : "GET");
    return toResponse(await apiCall(method, rel, parseBody(init?.body)));
  };

  const fallback = axios.getAdapter(axios.defaults.adapter);
  const adapter: AxiosAdapter = async (config: InternalAxiosRequestConfig) => {
    const full = axios.getUri(config);
    if (!full.startsWith("/api")) return fallback(config);
    const env = await apiCall(config.method ?? "get", full, parseBody(config.data));
    const wantsBinary = config.responseType === "blob" || config.responseType === "arraybuffer";
    const data = env.binary
      ? config.responseType === "arraybuffer"
        ? await binaryToBlob(env.binary).arrayBuffer()
        : binaryToBlob(env.binary)
      : wantsBinary
        ? new Blob([JSON.stringify(env.body)], { type: "application/json" })
        : env.body;
    const response = { data, status: env.status, statusText: String(env.status), headers: {}, config, request: {} };
    const valid = config.validateStatus ? config.validateStatus(env.status) : env.status >= 200 && env.status < 300;
    if (valid) return response;
    throw new AxiosError(
      `Request failed with status code ${env.status}`,
      env.status >= 500 ? AxiosError.ERR_BAD_RESPONSE : AxiosError.ERR_BAD_REQUEST,
      config,
      response.request,
      response,
    );
  };
  axios.defaults.adapter = adapter;
}
