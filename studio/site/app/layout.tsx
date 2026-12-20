import "./globals.css";
export const metadata = {
  title: "WATT Studio",
  description: "Edit, build and test WATT on a private virtual disk.",
};
export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
