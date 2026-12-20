import "./globals.css";

const url = "https://studio.wattlang.site/";
const title = "WATT Studio — Build and test WebAssembly in your browser";
const description =
  "Write WATT, run inline tests and download WebAssembly in a browser workspace. Sign in with ChatGPT and connect an MCP agent to your private disk.";
const image = {
  url: url + "studio-card.png",
  type: "image/png",
  width: 1200,
  height: 630,
  alt: "WATT Studio editor with a square function and a passing test",
};
export const metadata = {
  title,
  description,
  applicationName: "WATT Studio",
  alternates: { canonical: url },
  icons: { icon: "/favicon.svg", apple: "/apple-touch-icon.png" },
  robots: {
    index: true,
    follow: true,
    googleBot: { "max-image-preview": "large" },
  },
  openGraph: {
    title,
    description,
    url,
    type: "website",
    siteName: "WATT Studio",
    locale: "en_US",
    images: [image],
  },
  twitter: { card: "summary_large_image", title, description, images: [image] },
};
export const viewport = {
  width: "device-width",
  initialScale: 1,
  themeColor: "#10151d",
};
export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
