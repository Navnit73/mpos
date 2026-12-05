"use client";

import React from "react";
import { SessionProvider } from "@/lib/desktop-auth";
import { installDesktopApi } from "@/lib/desktop-api";
import { CurrencyProvider } from "@/context/CurrencyContext";

// Installed during render (not an effect) so children's first fetches already go through the Rust backend.
installDesktopApi();

export function AuthProvider({ children }: { children: React.ReactNode }) {
  return (
    <SessionProvider>
      <CurrencyProvider>{children}</CurrencyProvider>
    </SessionProvider>
  );
}
