import type { Metadata } from "next";
import { Inter } from "next/font/google";
import "./globals.css";
import { AuthProvider } from "@/components/providers/AuthProvider";

// SF Pro resolves from the system stack on Apple platforms (see --font-sans in globals.css);
// Inter is DESIGN.md's documented substitute everywhere else. Weight ladder: 300 / 400 / 600 / 700.
const inter = Inter({
  weight: ["300", "400", "600", "700"],
  variable: "--font-inter",
  subsets: ["latin"],
  display: "swap",
});

export const metadata: Metadata = {
  title: "Medishelf POS",
  description: "Medishelf POS — modern point of sale and inventory for pharmacies",
};

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  return (
    <html lang="en" className={inter.variable}>
      <body className="font-sans antialiased">
        <AuthProvider>
          {children}
        </AuthProvider>
      </body>
    </html>
  );
}

