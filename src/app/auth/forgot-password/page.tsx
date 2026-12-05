"use client";

import { useState } from "react";
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { z } from "zod";
import axios from "axios";
import { resetPasswordSchema } from "@/lib/validations";
import { SplitLayout } from "@/components/auth/SplitLayout";
import { RecoveryKeyStep } from "@/components/auth/RecoveryKeyStep";
import { Alert } from "@/components/ui/Alert";
import { Button } from "@/components/ui/Button";
import { Input } from "@/components/ui/Input";
import { Label } from "@/components/ui/Label";

type ResetForm = z.infer<typeof resetPasswordSchema>;

const errorText = "text-caption text-destructive";

export default function ForgotPasswordPage() {
  const router = useRouter();
  const [newKey, setNewKey] = useState("");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState("");

  const { register, handleSubmit, formState: { errors } } = useForm<ResetForm>({ resolver: zodResolver(resetPasswordSchema) });

  const onSubmit = async (data: ResetForm) => {
    if (loading) return;
    setLoading(true);
    setError("");
    try {
      const res = await axios.post("/api/auth/reset-password", data);
      setNewKey(res.data?.recovery_key ?? "");
      if (!res.data?.recovery_key) router.push("/auth/login/");
    } catch (err: any) {
      setError(err.response?.data?.error || "An unexpected error occurred");
    } finally {
      setLoading(false);
    }
  };

  if (newKey) {
    return (
      <RecoveryKeyStep
        title="Password updated. Save your new key"
        recoveryKey={newKey}
        onContinue={() => router.push("/auth/login/")}
      />
    );
  }

  return (
    <SplitLayout
      title="Reset password with recovery key"
      subtitle="Enter the email of the owner account, the recovery key you saved during setup, and a new password. There is no email reset."
    >
      <form onSubmit={handleSubmit(onSubmit)} className="space-y-5">
        {error && <Alert variant="destructive">{error}</Alert>}

        <div className="space-y-2">
          <Label htmlFor="forgot-email">Email</Label>
          <Input {...register("email")} id="forgot-email" autoComplete="email" aria-invalid={!!errors.email} type="email" disabled={loading} />
          {errors.email && <p className={errorText}>{errors.email.message}</p>}
        </div>

        <div className="space-y-2">
          <Label htmlFor="reset-key">Recovery key</Label>
          <Input {...register("recovery_key")} id="reset-key" autoComplete="off" spellCheck={false} aria-invalid={!!errors.recovery_key} disabled={loading} />
          {errors.recovery_key && <p className={errorText}>{errors.recovery_key.message}</p>}
        </div>

        <div className="space-y-2">
          <Label htmlFor="new-password">New Password</Label>
          <Input {...register("password")} id="new-password" type="password" autoComplete="new-password" aria-invalid={!!errors.password} disabled={loading} />
          {errors.password && <p className={errorText}>{errors.password.message}</p>}
        </div>

        <Button disabled={loading} type="submit" className="w-full mt-3">
          {loading ? "Resetting..." : "Reset password"}
        </Button>

        <p className="text-center text-caption text-ink-48 pt-2">
          Remembered your password?{" "}
          <Link href="/auth/login/" className="text-primary hover:underline underline-offset-[3px]">Sign in</Link>
        </p>
      </form>
    </SplitLayout>
  );
}
