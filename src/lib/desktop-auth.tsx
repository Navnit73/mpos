"use client";
// Local replacement for the parts of next-auth/react the app used (SessionProvider, useSession, signIn,
// signOut). Sessions live in the encrypted local database; the token survives app restarts.
import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { apiCall, getToken, installDesktopApi, setToken, SESSION_EVENT, TOKEN_KEY } from "./desktop-api";

export interface SessionUser {
  id: string;
  name: string;
  email: string;
  role: string;
  role_id: string | null;
  permissions: { module: string; action: string }[];
  tenant_id: string;
  tenant_status: string | null;
  subscription_lapsed: boolean;
  image?: string | null;
}
export interface Session {
  user: SessionUser;
  expires?: string;
}
type Status = "loading" | "authenticated" | "unauthenticated";
interface Ctx {
  data: Session | null;
  status: Status;
  update: (data?: unknown) => Promise<Session | null>;
}

const SessionContext = createContext<Ctx>({ data: null, status: "loading", update: async () => null });

export async function getSession(): Promise<Session | null> {
  installDesktopApi();
  if (!getToken()) return null;
  try {
    const res = await apiCall("GET", "/api/auth/session");
    return res.body?.user ? { user: res.body.user } : null;
  } catch {
    return null;
  }
}

export function SessionProvider({ children }: { children: React.ReactNode }) {
  const [data, setData] = useState<Session | null>(null);
  const [status, setStatus] = useState<Status>("loading");

  // Only the newest lookup may publish: a slow reply from before a login/logout must not overwrite the fresh state
  const latest = useRef(0);
  const refresh = useCallback(async () => {
    const id = ++latest.current;
    const s = await getSession();
    if (id === latest.current) {
      setData(s);
      setStatus(s ? "authenticated" : "unauthenticated");
    }
    return s;
  }, []);

  useEffect(() => {
    refresh();
    // Another window signing in/out changes the stored token without firing our own event
    const onStorage = (e: StorageEvent) => {
      if (e.key === TOKEN_KEY || e.key === null) refresh();
    };
    window.addEventListener(SESSION_EVENT, refresh);
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener(SESSION_EVENT, refresh);
      window.removeEventListener("storage", onStorage);
    };
  }, [refresh]);

  const value = useMemo(() => ({ data, status, update: async () => refresh() }), [data, status, refresh]);
  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}

export const useSession = () => useContext(SessionContext);

export interface SignInResult {
  ok: boolean;
  error?: string;
  code?: string;
  status: number;
  url: string | null;
}

export async function signIn(
  _provider: string,
  opts: { email?: string; password?: string; redirect?: boolean; callbackUrl?: string } = {},
): Promise<SignInResult> {
  installDesktopApi();
  const res = await apiCall("POST", "/api/auth/login", { email: opts.email, password: opts.password });
  if (res.status === 200 && res.body?.token) {
    setToken(res.body.token);
    if (opts.redirect !== false) window.location.assign(opts.callbackUrl ?? "/dashboard/");
    return { ok: true, status: 200, url: null };
  }
  return { ok: false, error: "CredentialsSignin", code: res.body?.code ?? "invalid_credentials", status: res.status, url: null };
}

export async function signOut(opts: { callbackUrl?: string; redirect?: boolean } = {}) {
  try {
    await apiCall("POST", "/api/auth/logout");
  } catch {
    // the local session is dropped below either way
  }
  setToken(null);
  if (opts.redirect !== false) window.location.assign(opts.callbackUrl ?? "/auth/login/");
}
