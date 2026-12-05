// Bridge between the unchanged frontend (`fetch('/api/..')`, axios) and the Rust backend.
// Every `/api/*` request becomes one Tauri command (`api_call`); the Rust router answers with the same
// status codes and JSON bodies the old Next.js routes produced.
import axios, { AxiosError, CanceledError, type AxiosAdapter, type InternalAxiosRequestConfig } from "axios";

export const TOKEN_KEY = "mpos_session_token";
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

// Statuses whose Response must have a null body (the constructor throws otherwise)
const NULL_BODY = new Set([101, 204, 205, 304]);

function toResponse(env: ApiEnvelope): Response {
  if (env.binary) {
    // Header values must be Latin-1 and quote-free or the Response constructor throws
    const filename = env.binary.filename.replace(/[^\x20-\x7e]|"/g, "_");
    return new Response(binaryToBlob(env.binary), {
      status: env.status,
      headers: {
        "content-type": env.binary.content_type,
        "content-disposition": `attachment; filename="${filename}"`,
      },
    });
  }
  if (NULL_BODY.has(env.status)) return new Response(null, { status: env.status });
  return new Response(JSON.stringify(env.body ?? null), {
    status: env.status,
    headers: { "content-type": "application/json" },
  });
}

function parseBody(body: unknown): unknown {
  // Form-style bodies have no JSON form; send their fields (files are not supported by the local API)
  if (body instanceof URLSearchParams || (typeof FormData !== "undefined" && body instanceof FormData)) {
    return Object.fromEntries(body.entries());
  }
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
    const isRequest = typeof Request !== "undefined" && input instanceof Request;
    const method = init?.method ?? (isRequest ? input.method : "GET");
    // fetch(new Request(url, { body })): the body lives on the Request, not in `init`
    const body = init?.body !== undefined ? init.body : isRequest && input.body ? await input.clone().text() : undefined;
    const signal = init?.signal ?? (isRequest ? input.signal : null);
    if (signal?.aborted) throw new DOMException("The operation was aborted.", "AbortError");
    let env: ApiEnvelope;
    try {
      env = await apiCall(method, rel, parseBody(body));
    } catch (e) {
      // Same failure shape as a dead network, so callers' `catch` paths behave
      throw new TypeError(e instanceof Error ? e.message : String(e));
    }
    if (signal?.aborted) throw new DOMException("The operation was aborted.", "AbortError");
    return toResponse(env);
  };

  const fallback = axios.getAdapter(axios.defaults.adapter);
  const adapter: AxiosAdapter = async (config: InternalAxiosRequestConfig) => {
    const full = axios.getUri(config);
    if (!full.startsWith("/api")) return fallback(config);
    if (config.signal?.aborted) throw new CanceledError(undefined, config);
    let env: ApiEnvelope;
    try {
      env = await apiCall(config.method ?? "get", full, parseBody(config.data));
    } catch (e) {
      throw new AxiosError(e instanceof Error ? e.message : String(e), AxiosError.ERR_NETWORK, config);
    }
    // The bridge can't abort an in-flight call, but a superseded request must still be reported as cancelled
    if (config.signal?.aborted) throw new CanceledError(undefined, config);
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
