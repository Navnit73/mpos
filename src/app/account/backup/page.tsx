"use client";

import { useCallback, useEffect, useState } from "react";
import axios from "axios";
import { Database, Download, FileJson, Upload } from "lucide-react";
import Swal, { destructiveSwalClasses } from "@/lib/swal";
import { isTauri } from "@/lib/desktop-api";
import { signOut } from "@/lib/desktop-auth";
import { Button } from "@/components/ui/Button";
import { Alert } from "@/components/ui/Alert";
import { Card, CardHeader, CardTitle, CardDescription, CardContent } from "@/components/ui/Card";
import { PageHeader } from "@/components/ui/PageHeader";
import { PageShell } from "@/components/ui/Page";
import { Spinner } from "@/components/ui/Spinner";

interface BackupInfo {
  data_dir: string;
  database: string;
  backups: { name: string; size: number; modified: string }[];
  app_version: string;
}

const formatSize = (bytes: number) => (bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1024))} KB`);
const stamp = () => new Date().toISOString().slice(0, 10);

/** Asks for a passphrase (twice when creating a backup). Resolves to null if cancelled. */
async function askPassphrase(confirmTwice: boolean, title: string, text: string): Promise<string | null> {
  const res = await Swal.fire({
    title,
    html: `<p style="margin-bottom:1rem">${text}</p><input id="bk-pass" type="password" class="swal2-input" placeholder="Passphrase (8+ characters)" autocomplete="off">` +
      (confirmTwice ? `<input id="bk-pass2" type="password" class="swal2-input" placeholder="Repeat passphrase" autocomplete="off">` : ""),
    showCancelButton: true,
    confirmButtonText: "Continue",
    focusConfirm: false,
    preConfirm: () => {
      const a = (document.getElementById("bk-pass") as HTMLInputElement).value;
      const b = confirmTwice ? (document.getElementById("bk-pass2") as HTMLInputElement).value : a;
      if (a.length < 8) return Swal.showValidationMessage("The passphrase must be at least 8 characters."), false;
      if (a !== b) return Swal.showValidationMessage("The two passphrases don't match."), false;
      return a;
    },
  });
  return res.isConfirmed ? (res.value as string) : null;
}

export default function BackupPage() {
  const [info, setInfo] = useState<BackupInfo | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [success, setSuccess] = useState("");
  const desktop = isTauri();

  const load = useCallback(async () => {
    try {
      const res = await axios.get<BackupInfo>("/api/backup/info");
      setInfo(res.data);
    } catch (err: any) {
      setError(err.response?.data?.error || "Failed to load backup details");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const run = async (name: string, fn: () => Promise<string | null>) => {
    if (busy) return;
    setError("");
    setSuccess("");
    setBusy(name);
    try {
      const done = await fn();
      if (done) setSuccess(done);
    } catch (err: any) {
      setError(err.response?.data?.error || err.message || "Something went wrong");
    } finally {
      setBusy("");
    }
  };

  const createBackup = () =>
    run("create", async () => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({ title: "Save backup", defaultPath: `medipos-backup-${stamp()}.mpbackup` });
      if (!path) return null;
      const passphrase = await askPassphrase(true, "Protect this backup", "You will need this passphrase to restore it. If you lose it, the backup cannot be opened.");
      if (!passphrase) return null;
      await axios.post("/api/backup/create", { path, passphrase });
      await load();
      return `Backup saved to ${path}`;
    });

  const restoreBackup = () =>
    run("restore", async () => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({ title: "Choose a backup to restore", multiple: false, directory: false });
      if (!path || Array.isArray(path)) return null;
      const passphrase = await askPassphrase(false, "Backup passphrase", "Enter the passphrase this backup was created with.");
      if (!passphrase) return null;
      const sure = await Swal.fire({
        icon: "warning",
        title: "Replace all current data?",
        text: "Everything on this computer (products, sales, customers, users) will be replaced by the contents of this backup. This cannot be undone. You will be signed out afterwards.",
        showCancelButton: true,
        confirmButtonText: "Replace my data",
        customClass: destructiveSwalClasses,
      });
      if (!sure.isConfirmed) return null;
      await axios.post("/api/backup/restore", { path, passphrase });
      await Swal.fire({ icon: "success", title: "Backup restored", text: "Please sign in again." });
      await signOut();
      return null;
    });

  const exportJson = () =>
    run("export", async () => {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({ title: "Export all data", defaultPath: `medipos-export-${stamp()}.json`, filters: [{ name: "JSON", extensions: ["json"] }] });
      if (!path) return null;
      await axios.post("/api/backup/export", { path });
      return `Data exported to ${path}. This file is not encrypted, so keep it private.`;
    });

  return (
    <PageShell className="max-w-3xl mx-0">
      <PageHeader title="Backup & Restore" description="Keep a safe copy of your store's data." />

      <Alert>
        <p>
          Your data is stored in an encrypted database on this computer. Backups are protected by a passphrase you choose.
          Keep that passphrase safe: without it a backup cannot be restored, and nobody can recover it for you.
        </p>
      </Alert>

      {error && <Alert variant="destructive">{error}</Alert>}
      {success && <Alert variant="success" role="status">{success}</Alert>}
      {!desktop && <Alert variant="warning">Backup and restore are only available in the desktop app.</Alert>}

      <Card>
        <CardHeader>
          <CardTitle>Back up now</CardTitle>
          <CardDescription>Create an encrypted copy you can store on a USB drive or another computer.</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-wrap gap-3">
          <Button onClick={createBackup} disabled={!desktop || !!busy} loading={busy === "create"}>
            <Download aria-hidden="true" /> Create backup
          </Button>
          <Button variant="outline" onClick={exportJson} disabled={!desktop || !!busy} loading={busy === "export"}>
            <FileJson aria-hidden="true" /> Export all data (JSON)
          </Button>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Restore from backup</CardTitle>
          <CardDescription>Replaces everything on this computer with the contents of a backup file.</CardDescription>
        </CardHeader>
        <CardContent>
          <Button variant="outline" onClick={restoreBackup} disabled={!desktop || !!busy} loading={busy === "restore"}>
            <Upload aria-hidden="true" /> Restore from backup
          </Button>
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Storage</CardTitle>
        </CardHeader>
        <CardContent className="space-y-3 text-caption text-ink">
          {loading ? (
            <Spinner />
          ) : info ? (
            <>
              <p className="flex items-center gap-2"><Database className="size-4 text-ink-48" aria-hidden="true" /> Database: <span className="break-all">{info.database}</span></p>
              <p>Data folder: <span className="break-all">{info.data_dir}</span></p>
              <p>App version: {info.app_version}</p>
              <div>
                <p className="font-semibold mb-1">Backups kept automatically</p>
                {info.backups.length === 0 ? (
                  <p className="text-ink-48">None yet.</p>
                ) : (
                  <ul className="space-y-1">
                    {info.backups.map((b) => (
                      <li key={b.name} className="flex justify-between gap-4">
                        <span className="break-all">{b.name}</span>
                        <span className="text-ink-48 shrink-0">{formatSize(b.size)} · {new Date(b.modified).toLocaleString()}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            </>
          ) : null}
        </CardContent>
      </Card>
    </PageShell>
  );
}
