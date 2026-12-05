"use client";

import { useEffect } from "react";
import { useRouter } from "next/navigation";
import { Spinner } from "@/components/ui/Spinner";
import { useSession } from "@/lib/desktop-auth";

export default function Home() {
  const { data, status } = useSession();
  const router = useRouter();

  useEffect(() => {
    if (status === "loading") return;
    const u = data?.user;
    router.replace(
      !u ? "/auth/login/" : u.tenant_status !== "ACTIVE" ? "/onboarding/create-store/" : u.role === "CASHIER" ? "/pos/sell/" : "/dashboard/",
    );
  }, [data, status, router]);

  return (
    <div className="min-h-screen flex items-center justify-center bg-background">
      <Spinner />
    </div>
  );
}
