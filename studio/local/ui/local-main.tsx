import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import Studio from "./app/studio";
import Privacy from "./app/privacy";
import "./app/globals.css";

type Session = { name: string; profile: string };
function LocalStudio() {
  const [session, setSession] = useState<Session | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const refresh = async () => {
    const result = await fetch("/api/local/session");
    if (result.ok) setSession(await result.json());
    else if (result.status !== 401) throw Error("Cannot open local Studio.");
    setLoaded(true);
  };
  useEffect(() => { void refresh().catch(() => { setError("Cannot open local Studio."); setLoaded(true); }); }, []);
  if (!loaded) return <p>Loading WATT Studio…</p>;
  if (session) return <Studio name={session.name} profile={session.profile} signOut="/local/sign-out" local />;
  return (
    <article className="welcome">
      <strong>WATT Studio · Local</strong>
      <h1>Build and test WebAssembly</h1>
      <form onSubmit={async event => {
        event.preventDefault();
        const form = event.currentTarget;
        const token = new FormData(form).get("token");
        form.reset();
        setError("");
        try {
          const result = await fetch("/api/local/sign-in", {
            method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token }),
          });
          if (!result.ok) throw Error("Sign-in failed.");
          await refresh();
        } catch { setError("Sign-in failed. Check your local token and try again."); }
      }}>
        <label>Local sign-in token<input required name="token" type="password" autoComplete="current-password" /></label>
        <button type="submit">Sign in</button>
      </form>
      {error && <p role="alert">{error}</p>}
      <Privacy local />
    </article>
  );
}
createRoot(document.getElementById("root")!).render(<LocalStudio />);
