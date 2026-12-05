// Backend output (PDF, CSV) comes back as a Blob through the desktop shim; these hand it to the user.

/** Saves a Blob through a temporary <a download>. */
export function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Opens a Blob (e.g. a PDF) in a new window; the URL is released after a minute. Returns the window or null if blocked. */
export function openBlob(blob: Blob): Window | null {
  const url = URL.createObjectURL(blob);
  const win = window.open(url, "_blank");
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
  return win;
}

/** Fetches a backend endpoint that returns a file and downloads it. */
export async function downloadFromApi(url: string, filename: string) {
  const { default: axios } = await import("axios");
  const res = await axios.get(url, { responseType: "blob" });
  downloadBlob(res.data, filename);
}
