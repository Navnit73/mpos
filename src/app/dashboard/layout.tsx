"use client";

import { Sidebar } from "@/components/dashboard/Sidebar";
import { Header } from "@/components/dashboard/Header";
import { RouteGuard } from "@/components/auth/RouteGuard";

export default function DashboardLayout({ children }: { children: React.ReactNode }) {
  return (
    <RouteGuard>
      {(session) => (
        <div className="min-h-screen bg-background">
          <Header session={session} withMobileMenu />
          <div className="flex">
            <Sidebar session={session} />
            <main className="flex-1 min-w-0">{children}</main>
          </div>
        </div>
      )}
    </RouteGuard>
  );
}
