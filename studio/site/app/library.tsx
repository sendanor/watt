"use client";
import { useState } from "react";
import { folders, group, search, sources } from "../worker/library.mjs";

export type Entry = [string, string];
export type Organization = {
  id: string;
  owner: string;
  projects: { id: string; files: Entry[] }[];
};
export async function catalog(): Promise<Organization[]> {
  const response = await fetch("/library.json", { credentials: "omit" });
  if (!response.ok) throw Error("Cannot load the source library.");
  return response.json();
}

export function Library({
  organizations,
  busy,
  install,
}: {
  organizations: Organization[];
  busy: boolean;
  install: (list: Entry[]) => void;
}) {
  const [query, setQuery] = useState("");
  const [chosen, setChosen] = useState("watt/examples/square/square.watt");
  const [scope, setScope] = useState("");
  const files: Entry[] = sources(organizations);
  const matches: Entry[] = search(scope ? group(files, scope) : files, query);
  const selected = matches.find(([path]) => path === chosen) ?? matches[0];
  const dirs: string[] = folders(files);
  const project = selected?.[0].split("/").slice(0, 2).join("/");
  const folder = scope || selected?.[0].split("/").slice(0, -1).join("/");
  const pack: Entry[] = folder ? group(files, folder) : [];
  return (
    <>
      <p>
        Copy a file or a complete folder to /home. Existing files are protected.
        Some sources require the{" "}
        <a
          href="https://github.com/sendanor/watt"
          target="_blank"
          rel="noreferrer"
        >
          native CLI
        </a>
        .
      </p>
      <label>
        Project or folder
        <select
          value={scope}
          onChange={(e) => {
            setScope(e.target.value);
            setQuery("");
          }}
        >
          <option value="">All organizations and projects</option>
          {organizations.map((org) => (
            <optgroup key={org.id} label={org.id + " · " + org.owner}>
              {dirs
                .filter((path) => path.startsWith(org.id + "/"))
                .map((path) => (
                  <option key={path} value={path}>
                    {path}/
                  </option>
                ))}
            </optgroup>
          ))}
        </select>
      </label>
      <label>
        Search files or code
        <input
          type="search"
          autoFocus
          placeholder="square, compiler, i32.mul…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </label>
      {selected ? (
        <>
          <label>
            {matches.length} matches
            <select
              size={5}
              value={selected[0]}
              onChange={(e) => setChosen(e.target.value)}
            >
              {matches.map(([path]) => (
                <option key={path}>{path}</option>
              ))}
            </select>
          </label>
          <div className="copy-buttons">
            <button
              className="primary"
              disabled={busy}
              onClick={() => install([selected])}
            >
              Copy file
            </button>
            <button disabled={busy} onClick={() => install(pack)}>
              Copy {folder}/ ({pack.length})
            </button>
            {project !== "watt/bootstrap" && (
              <button
                disabled={busy}
                onClick={() => install(group(files, "watt/bootstrap"))}
              >
                Copy WATT toolchain
              </button>
            )}
          </div>
          <pre className="preview">{selected[1]}</pre>
          <p>
            © 2026 Sendanor ·{" "}
            <a href="/LICENSE.txt" target="_blank" rel="noreferrer">
              MIT license for library files
            </a>
          </p>
        </>
      ) : (
        <p>No matching files. Try another name or instruction.</p>
      )}
    </>
  );
}
