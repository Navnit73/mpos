"use client";

import { AccountSidebar } from "@/components/account/AccountSidebar";
import { Header } from "@/components/dashboard/Header";
import { RouteGuard } from "@/components/auth/RouteGuard";

export default function AccountLayout({ children }: { children: React.ReactNode }) {
  return (
    <RouteGuard>
      {(session) => (
        <div className="min-h-screen bg-background">
          <Header session={session} />
          <div className="flex">
            <AccountSidebar session={session} />
            <div className="flex-1 min-w-0">
              <main>{children}</main>
            </div>
          </div>
        </div>
      )}
    </RouteGuard>
  );
}
