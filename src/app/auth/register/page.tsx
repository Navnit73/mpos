"use client";

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { signIn, useSession } from "@/lib/desktop-auth";
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { registerSchema } from "@/lib/validations";
import { SplitLayout } from "@/components/auth/SplitLayout";
import { Alert } from "@/components/ui/Alert";
import { Button } from "@/components/ui/Button";
import { Input } from "@/components/ui/Input";
import { Label } from "@/components/ui/Label";
import axios from "axios";
import { RecoveryKeyStep } from "@/components/auth/RecoveryKeyStep";

type RegisterForm = z.infer<typeof registerSchema>;

export default function RegisterPage() {
  const router = useRouter();
  const [error, setError] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const [recoveryKey, setRecoveryKey] = useState("");
  const [signedIn, setSignedIn] = useState(true);
  const { update } = useSession();

  // Setup is first-run only: once the owner exists, this page is closed
  useEffect(() => {
    axios.get("/api/auth/status").then((res) => {
      if (res.data?.setup_complete) router.replace("/auth/login/");
    }).catch(() => {});
  }, [router]);

  const { register, handleSubmit, formState: { errors } } = useForm<RegisterForm>({
    resolver: zodResolver(registerSchema)
  });

  const onSubmit = async (data: RegisterForm) => {
    setIsLoading(true);
    setError("");
    try {
      const created = await axios.post("/api/auth/register", data);

      // Sign straight in so the owner lands in onboarding instead of retyping credentials.
      const res = await signIn("credentials", {
        redirect: false,
        email: data.email,
        password: data.password,
      });
      const key = created.data?.recovery_key ?? "";
      if (res?.error) {
        // The key can't be shown again, so show it before sending the owner to sign in manually
        if (key) {
          setSignedIn(false);
          setRecoveryKey(key);
        } else router.push("/auth/login/?registered=true");
        return;
      }
      await update();
      setSignedIn(true);
      setRecoveryKey(key);
      return; // keep the button disabled so the account isn't submitted twice
    } catch (err: any) {
      setError(err.response?.data?.error || "An unexpected error occurred");
    }
    setIsLoading(false);
  };

  if (recoveryKey) {
    return <RecoveryKeyStep recoveryKey={recoveryKey} onContinue={() => router.push(signedIn ? "/onboarding/create-store/" : "/auth/login/?registered=true")} />;
  }

  return (
    <SplitLayout title="Set up your account" subtitle="Create the owner account for this computer. Everything stays on this device.">
      <form onSubmit={handleSubmit(onSubmit)} className="space-y-5">
        {error && <Alert variant="destructive">{error}</Alert>}

        <div className="space-y-2">
          <Label htmlFor="register-name">Full Name</Label>
          <Input
            {...register("name")}
            id="register-name"
            autoComplete="name"
            aria-invalid={!!errors.name}
            type="text"
          />
          {errors.name && <p className="text-caption text-destructive">{errors.name.message}</p>}
        </div>

        <div className="space-y-2">
          <Label htmlFor="register-email">Email</Label>
          <Input
            {...register("email")}
            id="register-email"
            autoComplete="email"
            aria-invalid={!!errors.email}
            type="email"
          />
          {errors.email && <p className="text-caption text-destructive">{errors.email.message}</p>}
        </div>

        <div className="space-y-2">
          <Label htmlFor="register-password">Password</Label>
          <Input
            {...register("password")}
            id="register-password"
            autoComplete="new-password"
            aria-invalid={!!errors.password}
            type="password"
          />
          {errors.password && <p className="text-caption text-destructive">{errors.password.message}</p>}
        </div>

        <Button disabled={isLoading} type="submit" className="w-full mt-3">
          {isLoading ? "Creating account..." : "Create owner account"}
        </Button>
      </form>
    </SplitLayout>
  );
}
