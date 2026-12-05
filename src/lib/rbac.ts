import { Session } from "@/lib/desktop-auth";
import { Role, Permission } from "./validations";

function getEquivalentActions(action: string): string[] {
  const upper = action.toUpperCase();
  if (upper === "UPDATE" || upper === "EDIT") return ["UPDATE", "EDIT"];
  if (upper === "VIEW" || upper === "READ") return ["VIEW", "READ"];
  if (upper === "CREATE" || upper === "ADD") return ["CREATE", "ADD"];
  return [upper];
}

export function hasPermissionSync(session: Session | null, module: string, action: string): boolean {
  if (!session || !session.user) return false;
  
  const userRole = (session.user as any).role as Role;
  if (userRole === "OWNER") return true;

  const permissions = (session.user as any).permissions as Permission[] || [];
  const acceptedActions = getEquivalentActions(action);
  return permissions.some(p => p.module === module && acceptedActions.includes(p.action.toUpperCase()));
}

/** The POS screens (and /api/pos/*) accept either the POS or the SALES module, same as the backend. */
export function canUsePos(session: Session | null): boolean {
  return (["POS", "SALES"] as const).some((m) => hasPermissionSync(session, m, "CREATE") || hasPermissionSync(session, m, "VIEW"));
}

/** True when the user already holds every one of these permissions (owners hold everything). */
export function canGrantPermissions(session: Session | null, permissions: Array<{ module: string; action: string }>): boolean {
  return permissions.every((p) => hasPermissionSync(session, p.module, p.action));
}
