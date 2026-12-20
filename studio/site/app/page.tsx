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
        <strong>WATT Studio</strong>
        <h1>Build and test WebAssembly</h1>
        <p>
          Write WATT in the browser. Run inline tests, download Wasm and connect
          an MCP client to your own disk. No API key required.
        </p>
        <a className="signin" target="_top" href={chatGPTSignInPath("/")}>
          Continue with ChatGPT
        </a>
        <Privacy />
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
