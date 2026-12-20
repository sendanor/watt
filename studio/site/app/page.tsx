import {
  getChatGPTUser,
  chatGPTSignInPath,
  chatGPTSignOutPath,
} from "./chatgpt-auth";
import { digest } from "../worker/access.mjs";
import Studio from "./studio";
import Privacy from "./privacy";
export const dynamic = "force-dynamic";
export default async function Page() {
  const user = await getChatGPTUser();
  if (!user)
    return (
      <article className="welcome">
        <script
          type="application/ld+json"
          dangerouslySetInnerHTML={{
            __html: JSON.stringify({
              "@context": "https://schema.org",
              "@type": "WebApplication",
              name: "WATT Studio",
              url: "https://studio.wattlang.site/",
              image: "https://studio.wattlang.site/studio-card.png",
              applicationCategory: "DeveloperApplication",
              license: "https://studio.wattlang.site/STUDIO-LICENSE.txt",
              operatingSystem: "Web browser",
              inLanguage: "en",
              description:
                "Write, build and test WebAssembly Typed Text with a persistent workspace and MCP tools.",
            }),
          }}
        />
        <strong>WATT Studio</strong>
        <h1>Build and test WebAssembly</h1>
        <p>
          Write WATT in the browser. Run inline tests, download Wasm and connect
          an MCP client to your own disk. No API key required.
        </p>
        <div className="welcome-actions">
          <a className="signin" target="_top" href={chatGPTSignInPath("/")}>
            Continue with ChatGPT
          </a>
          <a className="learn" href="https://wattlang.site/">
            Explore WATT <span aria-hidden="true">↗</span>
          </a>
        </div>
        <Privacy />
        <small>
          <a href="/STUDIO-LICENSE.txt">Studio license · FSL-1.1-MIT</a>
        </small>
      </article>
    );
  return (
    <Studio
      name={user.displayName}
      profile={await digest("profile:" + user.userId)}
      signOut={chatGPTSignOutPath()}
    />
  );
}
