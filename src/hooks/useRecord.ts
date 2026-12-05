"use client";

import { useState, useEffect } from "react";
import axios from "axios";

/**
 * Loads one record for a `view/?id=` or `edit/?id=` page. With no `url` (missing id) it is simply not loading
 * and has no data. The result is keyed by url, so navigating to another id never shows the previous record.
 */
export function useRecord<T>(url: string | null, errorMessage: string) {
  const [state, setState] = useState<{ url: string; data: T | null; error: string } | null>(null);

  useEffect(() => {
    if (!url) return;
    let cancelled = false;
    axios
      .get<T>(url)
      .then((res) => { if (!cancelled) setState({ url, data: res.data, error: "" }); })
      .catch((err: unknown) => {
        if (cancelled) return;
        const msg = axios.isAxiosError(err) ? (err.response?.data as { error?: string } | undefined)?.error : undefined;
        setState({ url, data: null, error: msg || errorMessage });
      });
    return () => { cancelled = true; };
  }, [url, errorMessage]);

  const current = url && state?.url === url ? state : null;
  return { data: current?.data ?? null, error: current?.error ?? "", isLoading: !!url && !current };
}
