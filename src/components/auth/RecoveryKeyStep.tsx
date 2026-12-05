"use client";

import { useState } from "react";
import { Check, Copy } from "lucide-react";
import { SplitLayout } from "@/components/auth/SplitLayout";
import { Alert } from "@/components/ui/Alert";
import { Button } from "@/components/ui/Button";

/** Shown once after the owner account is created or the password is reset: the key can't be shown again. */
export function RecoveryKeyStep({
  recoveryKey,
  onContinue,
  title = "Save your recovery key",
}: {
  recoveryKey: string;
  onContinue: () => void;
  title?: string;
}) {
  const [copied, setCopied] = useState(false);
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(recoveryKey);
      setCopied(true);
      setTimeout(() => setCopied(false), 2000);
    } catch {
      // clipboard unavailable: the key is selectable on screen
    }
  };

  return (
    <SplitLayout title={title} subtitle="This key is the only way to reset the owner password. There is no email recovery.">
      <div className="space-y-5">
        <Alert variant="warning">
          Write it down or store it in a password manager. If you lose both your password and this key, nobody can
          recover your account.
        </Alert>
        <div className="rounded-md border border-hairline bg-parchment p-4 flex items-center justify-between gap-3">
          <code className="text-body font-semibold text-ink break-all select-all tabular">{recoveryKey}</code>
          <Button type="button" variant="outline" onClick={copy} className="shrink-0">
            {copied ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}
            {copied ? "Copied" : "Copy"}
          </Button>
        </div>
        <label className="flex items-start gap-3 text-body text-ink cursor-pointer">
          <input type="checkbox" checked={saved} onChange={(e) => setSaved(e.target.checked)} className="mt-1 size-4" />
          I have stored this key somewhere safe
        </label>
        <Button
          type="button"
          disabled={!saved || busy}
          onClick={() => {
            setBusy(true);
            onContinue();
          }}
          className="w-full"
        >
          Continue
        </Button>
      </div>
    </SplitLayout>
  );
}
