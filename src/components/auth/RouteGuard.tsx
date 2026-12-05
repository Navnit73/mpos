"use client";
// Client-side replacement for the old server `authorized` callback: same redirect rules, evaluated from the
// local session. Children render only once the session is known and the current path is allowed.
import { useEffect } from "react";
import { usePathname, useRouter } from "next/navigation";
import { Spinner } from "@/components/ui/Spinner";
import { useSession, type Session } from "@/lib/desktop-auth";
import { canUsePos, hasPermissionSync } from "@/lib/rbac";

/** Where this session must go instead of `pathname` (null = allowed). */
export function getRedirect(session: Session | null, rawPath: string): string | null {
  const pathname = rawPath.replace(/\/+$/, "") || "/";
  const starts = (p: string) => pathname === p || pathname.startsWith(p + "/");
  const isOnDashboard = starts("/dashboard");
  const isOnOnboarding = starts("/onboarding");
  const isOnPos = starts("/pos");
  const isOnAccount = starts("/account");

  if (!session?.user) return isOnDashboard || isOnOnboarding || isOnPos || isOnAccount ? "/auth/login/" : null;

  const { tenant_status, role } = session.user;
  const can = (m: string, a: string) => hasPermissionSync(session, m, a);

  if ((isOnDashboard || isOnPos || isOnAccount) && tenant_status !== "ACTIVE") return "/onboarding/create-store/";
  if (isOnOnboarding && tenant_status === "ACTIVE") return "/dashboard/";
  if (isOnDashboard && role === "CASHIER") return "/pos/sell/";

  if (isOnAccount) {
    if (starts("/account/users") && !can("USERS", "VIEW")) return "/dashboard/";
    if (starts("/account/permissions") && !can("ROLES", "VIEW")) return "/dashboard/";
    if (starts("/account/activity") && !can("SETTINGS", "VIEW")) return "/dashboard/";
    if (starts("/account/backup") && role !== "OWNER") return "/dashboard/";
  }

  if (isOnDashboard) {
    if (pathname === "/dashboard" && !can("REPORTS", "VIEW")) {
      if (canUsePos(session)) return "/pos/sell/";
      if (can("PRODUCTS", "VIEW")) return "/dashboard/products/";
      if (can("INVENTORY", "VIEW")) return "/dashboard/inventory/stock-list/";
      return "/account/profile/";
    }
    if (starts("/dashboard/products") && !can("PRODUCTS", "VIEW")) return "/dashboard/";
    if (starts("/dashboard/inventory") && !can("INVENTORY", "VIEW")) return "/dashboard/";
    if (starts("/dashboard/reports") && !can("REPORTS", "VIEW")) return "/dashboard/";
    if (starts("/dashboard/suppliers") && !can("PRODUCTS", "VIEW")) return "/dashboard/";
    if (starts("/dashboard/customers") && !can("CUSTOMERS", "VIEW")) return "/dashboard/";
    if (starts("/dashboard/audit-logs") && !can("AUDIT_LOGS", "VIEW")) return "/dashboard/";
  }

  if (isOnPos && !canUsePos(session)) return "/dashboard/";
  return null;
}

export function RouteGuard({ children }: { children: React.ReactNode | ((session: Session | null) => React.ReactNode) }) {
  const { data, status } = useSession();
  const pathname = usePathname();
  const router = useRouter();
  const target = status === "loading" ? null : getRedirect(data, pathname);

  useEffect(() => {
    if (target) router.replace(target);
  }, [target, router]);

  if (status === "loading" || target) {
    return (
      <div className="min-h-screen flex items-center justify-center bg-background">
        <Spinner />
      </div>
    );
  }
  return <>{typeof children === "function" ? children(data) : children}</>;
}
