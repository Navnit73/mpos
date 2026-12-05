// Backend output (PDF, CSV) comes back as a Blob through the desktop shim; these hand it to the user.
// Inside the Tauri webview blob downloads / pop-ups are unreliable, so bytes go to Rust (native save dialog,
// system PDF viewer, native print). In a plain browser (tests) the standard DOM paths are used.
import { isTauri } from "./desktop-api";

async function toBase64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

function anchorDownload(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Saves a Blob: native "Save as" dialog in the desktop app, a normal download in a browser. */
export async function downloadBlob(blob: Blob, filename: string): Promise<void> {
  if (!isTauri()) return anchorDownload(blob, filename);
  const { save } = await import("@tauri-apps/plugin-dialog");
  const path = await save({ defaultPath: filename });
  if (!path) return; // cancelled
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("save_file", { path, dataBase64: await toBase64(blob) });
}

/** Opens a Blob (e.g. a PDF) in the system viewer (desktop) or a new window (browser); falls back to saving. */
export async function openBlob(blob: Blob, filename = "document.pdf"): Promise<void> {
  if (isTauri()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("open_temp_file", { name: filename, dataBase64: await toBase64(blob) });
      return;
    } catch (err) {
      console.error("Could not open file with the system viewer", err);
      return downloadBlob(blob, filename);
    }
  }
  const url = URL.createObjectURL(blob);
  const win = window.open(url, "_blank");
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  if (!win) anchorDownload(blob, filename);
}

/** Prints the current page (receipts use a print-only copy; see @media print rules). */
export async function printPage(): Promise<void> {
  if (isTauri()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("print_page");
      return;
    } catch {
      // not supported on this platform: window.print() works there
    }
  }
  window.print();
}

/** Fetches a backend endpoint that returns a file and downloads it. */
export async function downloadFromApi(url: string, filename: string) {
  const { default: axios } = await import("axios");
  const res = await axios.get(url, { responseType: "blob" });
  await downloadBlob(res.data, filename);
}
