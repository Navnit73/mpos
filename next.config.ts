import type { NextConfig } from "next";

// The desktop app ships the frontend as a static export that Tauri serves locally;
// all data access goes through the Rust backend (src-tauri), so there is no Node server.
const nextConfig: NextConfig = {
  output: "export",
  trailingSlash: true,
  images: { unoptimized: true },
  turbopack: {
    root: __dirname,
  },
};

export default nextConfig;
