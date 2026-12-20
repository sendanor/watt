"use client";
import { absolute, parent, resolvePath } from "../worker/paths.mjs";
import { agentArgs } from "../worker/terminal.mjs";
import { group, search, sources } from "../worker/library.mjs";
import { catalog, Library, type Entry, type Organization } from "./library";
import { digest } from "../worker/access.mjs";
import Privacy from "./privacy";
import { useEffect, useRef, useState } from "react";
import {
  Braces,
  Check,
  ChevronDown,
  CircleHelp,
  Download,
  FileCode2,
  FilePlus2,
  FlaskConical,
  FolderOpen,
  FolderPlus,
  HardDrive,
  BookOpen,
  Menu,
  Play,
  RefreshCw,
  Save,
  Settings2,
  Terminal,
  X,
} from "lucide-react";

type Connection = {
  id: string;
  label: string;
  expires: number;
  writable: boolean;
};
type Disk = {
  toolset: { folder: string; revision: number } | null;
  connections: Connection[];
  directories: string[];
  files: Record<string, string>;
  artifacts: Record<string, string>;
  revision: number;
  model: string | null;
  ready: boolean;
};
type Line = { label: string; text: string; bad?: boolean };
type Draft = { source: string; path: string; revision: number; output: string };
async function send<T = unknown>(
  profile: string,
  action: string,
  params: Record<string, unknown> = {},
) {
  const response = await fetch("/api/studio", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Watt-Studio": "1",
      "X-Watt-Profile": profile,
    },
    body: JSON.stringify({ action, ...params }),
  });
  if (response.status === 401) throw Error("Sign in again to continue.");
  const data = (await response.json()) as T & { error?: string };
  if (!response.ok) throw Error(data.error);
  return data;
}

function highlight(source: string) {
  // Keep the full compiler editable without tens of thousands of spans.
  if (source.length > 32768) return source;
  return source
    .split(
      /(;;[^\n]*|"[^"\n]*"|\$[\w.-]+|\b(?:module|func|export|import|result|param|local|test|args|expect|call|if|then|else|loop|block)\b|\b(?:i32|i64|f32|f64|local|global)\.[\w_]+|\b-?\d+\b)/g,
    )
    .map((text, i) => {
      if (i % 2 === 0) return text;
      const cls = text.startsWith(";;")
        ? "comment"
        : text.startsWith('"')
          ? "string"
          : text.startsWith("$")
            ? "symbol"
            : /^\d/.test(text)
              ? "number"
              : text.includes(".")
                ? "op"
                : "keyword";
      return (
        <span key={i} className={cls}>
          {text}
        </span>
      );
    });
}

export default function Studio({
  name,
  profile,
  signOut,
}: {
  name: string;
  profile: string;
  signOut: string;
}) {
  function request<T = unknown>(
    action: string,
    params: Record<string, unknown> = {},
  ) {
    return send<T>(profile, action, params);
  }
  const [library, setLibrary] = useState<Organization[]>([]);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [token, setToken] = useState("");
  const [disk, setDisk] = useState<Disk>({
    toolset: null,
    connections: [],
    directories: [],
    files: {},
    artifacts: {},
    revision: 0,
    model: null,
    ready: false,
  });
  const [cwd, setCwd] = useState("");
  const [path, setPath] = useState("");
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(true);
  const [menu, setMenu] = useState(false);
  const [lines, setLines] = useState<Line[]>([]);
  const [cmd, setCmd] = useState("");
  const [pos, setPos] = useState([1, 1]);
  const [error, setError] = useState("");
  const [dialog, setDialog] = useState("");
  const [entry, setEntry] = useState("main");
  const modal = useRef<HTMLDialogElement>(null);
  const code = useRef<HTMLPreElement>(null);
  const nums = useRef<HTMLDivElement>(null);
  const editor = useRef<HTMLTextAreaElement>(null);
  const log = useRef<HTMLDivElement>(null);
  const dirty = !!path && text !== disk.files[path];
  function print(label: string, text: string, bad = false) {
    setLines((old) => [...old.slice(-29), { label, text, bad }]);
  }
  function show(what: string) {
    setDialog(what);
    setError("");
    modal.current?.showModal();
  }
  function close() {
    modal.current?.close();
    setToken("");
    setDraft(null);
    setDialog("");
  }
  function select(file: string, ws = disk) {
    if (typeof file !== "string" || (!Object.hasOwn(ws.files, file) && file))
      throw Error("File not found.");
    setPath(file);
    setText(ws.files[file] ?? "");
    setMenu(false);
    setEntry(file === "add.watt" ? "add 2 3" : "main");
    setPos([1, 1]);
    if (editor.current)
      editor.current.scrollTop = editor.current.scrollLeft = 0;
  }
  async function reload(file?: string) {
    const next: Disk = await request<Disk>("workspace");
    setDisk(next);
    if (cwd && !next.directories.includes(cwd)) setCwd("");
    select(
      file && Object.hasOwn(next.files, file)
        ? file
        : (Object.keys(next.files)[0] ?? ""),
      next,
    );
  }
  function switchTools(folder: string | null) {
    void task(async () => {
      const { revision } = await request<{ revision: number }>("set_toolset", {
        revision: disk.revision,
        folder,
      });
      setDisk({
        ...disk,
        revision,
        toolset: folder ? { folder, revision: disk.revision } : null,
      });
      print(
        "Settings",
        folder ? "Using private tools from " + folder : "Using bundled tools.",
      );
      close();
    });
  }
  async function task(fn: () => Promise<void>) {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      const msg = e instanceof Error ? e.message : "Request failed";
      setError(msg);
      print("Error", msg, true);
    } finally {
      setBusy(false);
    }
  }
  useEffect(() => {
    void task(() => reload("main.watt"));
  }, []);
  useEffect(() => {
    if (log.current) log.current.scrollTop = log.current.scrollHeight;
  }, [lines]);
  useEffect(() => {
    function leave(e: BeforeUnloadEvent) {
      if (dirty) {
        e.preventDefault();
        e.returnValue = true;
      }
    }
    window.addEventListener("beforeunload", leave);
    return () => window.removeEventListener("beforeunload", leave);
  }, [dirty]);
  async function save() {
    if (!dirty) return disk.revision;
    const { revision } = await request<{ revision: number }>("write_source", {
      revision: disk.revision,
      path,
      source: text,
    });
    setDisk({ ...disk, revision, files: { ...disk.files, [path]: text } });
    return revision;
  }
  async function install(list: Entry[]) {
    if (dirty) throw Error("Save edits before importing files.");
    if (!list.length) throw Error("No matching library source.");
    await request("install", { entries: list, revision: disk.revision });
    const file =
      list.find(([path]) => path.endsWith("/main.watt"))?.[0] ?? list[0][0];
    await reload(file);
    setCwd(parent(file));
    close();
    print("library", "Copied " + list.length + " file(s) under /home.");
  }
  // The Worker runs watt.wasm. The editor only handles UI capabilities
  // requested by that guest, after its command has been parsed.
  function download(name: string, data: string) {
    const link = document.createElement("a");
    const mime = name.endsWith(".json")
      ? "application/json"
      : "application/wasm";
    link.href = "data:" + mime + ";base64," + data;
    link.download = name.split("/").pop()!;
    link.click();
  }
  async function execute(raw: string) {
    type Reply = {
      output: string;
      passed: boolean;
      revision: number;
      open?: string;
      save?: boolean;
      intent?: string[];
      cwd?: string;
      download?: { path: string; wasm: string };
    };
    const runGuest = (revision: number, dirty: boolean) =>
      request<Reply>("shell", { raw, cwd, current: path, dirty, revision });
    let reply = await runGuest(disk.revision, dirty);
    if (reply.save) reply = await runGuest(await save(), false);
    if (!reply.intent) {
      if (reply.cwd !== undefined) setCwd(reply.cwd);
      if (reply.revision !== disk.revision) {
        if (dirty && !reply.download) {
          const next = await request<Disk>("workspace");
          if (next.revision !== reply.revision)
            throw Error("Disk changed. Reload before saving.");
          setDisk(next);
        } else await reload(reply.open ?? path);
      }
      if (reply.download) download(reply.download.path, reply.download.wasm);
      return print(raw, reply.output.trimEnd() || "Done", !reply.passed);
    }
    const [verb, ...args] = reply.intent;
    if (verb === "clear") return setLines([]);
    const resolve = (arg: string) => resolvePath(disk, cwd, arg);
    if (verb === "disk") {
      const op = args.shift();
      if (op === "list")
        return print(
          raw,
          [...Object.keys(disk.files), ...Object.keys(disk.artifacts)]
            .sort()
            .map(absolute)
            .join("\n"),
        );
      if (op !== "cat")
        throw Error(
          "Use disk list or disk cat FILE. Disk administration requires the native CLI.",
        );
      const file = resolve(args[0]);
      if (!Object.hasOwn(disk.files, file)) throw Error("File not found.");
      return print(raw, disk.files[file]);
    }
    if (verb === "library") {
      const organizations = library.length ? library : await catalog();
      setLibrary(organizations);
      const files: Entry[] = sources(organizations);
      const [op, ...rest] = args;
      const name = rest.join(" ");
      if (!op) return show("library");
      if (op === "orgs" && !name)
        return print(
          raw,
          organizations.map((org) => org.id + "  " + org.owner).join("\n"),
        );
      if (op === "projects")
        return print(
          raw,
          organizations
            .filter((org) => !name || org.id === name)
            .flatMap((org) => org.projects.map((p) => org.id + "/" + p.id))
            .join("\n") || "No matches.",
        );
      if (op === "install") return install(group(files, name));
      if (op === "show") {
        const source = files.find(([path]) => path === name);
        if (!source) throw Error("Unknown library source.");
        return print(raw, source[1]);
      }
      if (op !== "list" && op !== "search")
        throw Error(
          "Use library orgs, projects, list, search, show or install.",
        );
      return print(
        raw,
        (search(files, name) as Entry[]).map(([path]) => path).join("\n") ||
          "No matches.",
      );
    }
    if (verb === "index") {
      const files = args.length
        ? args.map(resolve)
        : Object.keys(disk.files).sort();
      const lines = await Promise.all(
        files.map(async (file) => {
          if (!Object.hasOwn(disk.files, file)) throw Error("File not found.");
          const source = disk.files[file];
          return (
            file +
            "  " +
            new TextEncoder().encode(source).length +
            " bytes  " +
            (await digest(source))
          );
        }),
      );
      return print(raw, lines.join("\n"));
    }
    if (verb === "repl")
      return print(
        raw,
        (await request<{ output: string }>("repl", { expr: args.join(" ") }))
          .output,
      );
    if (
      ["model", "models", "ask", "explain", "generate", "optimize"].includes(
        verb,
      )
    ) {
      if (!disk.model || !disk.ready)
        throw Error(
          "AI commands are off. Add your own key in Settings or connect an MCP agent.",
        );
      if (verb === "models")
        return print(
          raw,
          (await request<{ models: string[] }>("models")).models.join("\n"),
        );
      if (verb === "model") {
        if (args.length > 1) throw Error("Use model [ID].");
        if (args.length) {
          await request("select_model", { model: args[0] });
          setDisk({ ...disk, model: args[0] });
        }
        return print(raw, args[0] ?? disk.model);
      }
      if (dirty && verb !== "ask")
        throw Error(
          "Save your edits first. Agent commands use the saved disk.",
        );
      const opts = verb === "ask" ? null : agentArgs(verb, args, resolve, path);
      const names = opts
        ? [
            ...(verb === "generate" ? [] : [opts.path]),
            ...opts.use,
            opts.suite,
          ].filter(Boolean)
        : [];
      if (
        !confirm(
          "Send this request" +
            (names.length
              ? " and selected source from " + names.join(", ")
              : "") +
            " to OpenAI using " +
            disk.model +
            "? API charges may apply.",
        )
      )
        return;
      const response = await request<Draft>(
        verb,
        opts
          ? { ...opts, revision: disk.revision }
          : { question: args.join(" ") },
      );
      print(raw, response.output);
      if (response.source) {
        setDraft(response);
        show("draft");
      }
      return;
    }
    if (dirty) throw Error("Save the current file before changing files.");
    if (["open", "new", "rm", "mv"].includes(verb)) {
      if (args.length !== (verb === "mv" ? 2 : 1))
        throw Error("Check command arguments with help.");
      args[0] = resolve(args[0]);
      if (args.length === 2) {
        const to = resolve(args[1]);
        args[1] =
          !to || disk.directories.includes(to)
            ? (to ? to + "/" : "") + args[0].split("/").pop()
            : to;
      }
    }
    if (verb === "open") return select(args[0]);
    if (verb === "new") {
      if (Object.hasOwn(disk.files, args[0]))
        throw Error("File already exists.");
      await request("write_source", {
        path: args[0],
        source:
          '(module\n  (func $main (export "main") (result i32)\n    (i32.const 0)))\n',
        revision: disk.revision,
      });
      await reload(args[0]);
    } else if (["rm", "mv"].includes(verb)) {
      if (verb === "rm" && !confirm("Delete " + args[0] + "?")) return;
      await request(verb === "rm" ? "delete_source" : "move_source", {
        path: args[0],
        to: args[1],
        revision: disk.revision,
      });
      await reload(args[1] ?? path);
    } else throw Error("Unknown command. Type help to see available commands.");
    print(raw, "Done");
  }
  const action = (s: string) => void task(() => execute(s));
  const run = () => action("run " + absolute(path) + " " + entry);
  const disabled = busy || !path;
  return (
    <main className={menu ? "expanded" : ""}>
      <header>
        <button
          className="mobile icon"
          aria-label="Toggle files"
          onClick={() => setMenu(!menu)}
        >
          <Menu />
        </button>
        <strong>
          <svg viewBox="0 0 36 32" width="35" height="31" aria-hidden="true">
            <path
              fill="#58e2ae"
              d="M1 4h7l5 16 4-10h5l4 10 4-16h6l-7 24h-6l-4-10-4 10H9z"
            />
          </svg>
          WATT <span>Studio</span>
        </strong>
        <span className="spacer" />
        <button
          className="quiet"
          title="Source library"
          disabled={busy}
          onClick={() => action("library")}
        >
          <BookOpen />
          <span>Library</span>
        </button>
        <button
          className="quiet"
          onClick={() => action("help")}
          title="Terminal help"
        >
          <CircleHelp />
          <span>Help</span>
        </button>
        <button
          className="quiet"
          onClick={() => show("settings")}
          title="Settings"
        >
          <Settings2 />
          <span>Settings</span>
        </button>
        <button
          className="avatar"
          title={name}
          onClick={() => show("settings")}
        >
          {name[0]?.toUpperCase()}
        </button>
      </header>
      <aside>
        <div className="bar">
          <b>Explorer</b>
          <span className="spacer" />
          <button
            className="icon"
            title="Reload disk"
            disabled={busy}
            onClick={() => {
              if (!dirty || confirm("Discard edits and reload?"))
                void task(() => reload(path));
            }}
          >
            <RefreshCw />
          </button>
          <button
            className="icon"
            title="New directory"
            disabled={busy}
            onClick={() => show("directory")}
          >
            <FolderPlus />
          </button>
          <button
            className="icon"
            title="New file"
            disabled={busy || dirty}
            onClick={() => show("file")}
          >
            <FilePlus2 />
          </button>
        </div>
        <div className="folder">
          <ChevronDown />
          <FolderOpen /> <span title={absolute(cwd)}>{absolute(cwd)}</span>
        </div>
        <nav>
          {cwd && (
            <button
              title="Parent directory"
              disabled={busy}
              onClick={() => setCwd(parent(cwd))}
            >
              <FolderOpen />
              ..
            </button>
          )}
          {disk.directories
            .filter((d) => parent(d) === cwd)
            .sort()
            .map((d) => (
              <button
                key={d}
                title={absolute(d)}
                disabled={busy}
                onClick={() => setCwd(d)}
              >
                <FolderOpen />
                <span>{d.split("/").pop()}/</span>
              </button>
            ))}
          {Object.keys(disk.files)
            .filter((f) => parent(f) === cwd)
            .sort()
            .map((f) => (
              <button
                key={f}
                title={f}
                disabled={busy}
                className={f === path ? "chosen" : ""}
                onClick={() => {
                  if (f !== path)
                    void task(async () => {
                      await save();
                      select(f);
                    });
                  else setMenu(false);
                }}
              >
                <FileCode2 />
                <span>{f.split("/").pop()}</span>
                {f === path && dirty ? "•" : ""}
              </button>
            ))}
          {Object.keys(disk.artifacts)
            .filter((f) => parent(f) === cwd)
            .sort()
            .map((f) => (
              <button
                key={f}
                title={"Download " + f}
                disabled={busy}
                onClick={() => download(f, disk.artifacts[f])}
              >
                <Download />
                <span>{f.split("/").pop()}</span>
              </button>
            ))}
        </nav>
        <div className="disk">
          <HardDrive />
          Private disk
          <span className="spacer" />r{disk.revision}
        </div>
      </aside>
      <section>
        <div className="tools">
          <div className="tab">
            <FileCode2 />
            <span>{path || "Workspace"}</span>
            {dirty ? "•" : ""}
          </div>
          <span className="spacer" />
          <button
            disabled={!dirty || busy}
            title="Save (Ctrl+S)"
            onClick={() =>
              void task(async () => {
                await save();
              })
            }
          >
            <Save />
            <span>Save</span>
          </button>
          <button
            disabled={disabled}
            title="Build and download Wasm"
            onClick={() => action("build " + absolute(path))}
          >
            <Download />
            <span>Build</span>
          </button>
          <button
            disabled={disabled}
            onClick={() => action("test " + absolute(path))}
          >
            <FlaskConical />
            Test
          </button>
          <button className="primary" disabled={disabled} onClick={run}>
            <Play fill="currentColor" />
            Run
          </button>
        </div>
        <div className="entry">
          <Braces /> Export{" "}
          <input
            aria-label="Export and arguments"
            value={entry}
            onChange={(e) => setEntry(e.target.value)}
          />
          <small>Ctrl + Enter</small>
        </div>
        <div className="edit">
          <div ref={nums} className="numbers" aria-hidden="true">
            {text
              .split("\n")
              .map((_, i) => i + 1)
              .join("\n")}
          </div>
          <div className="layers">
            <pre aria-hidden="true" ref={code}>
              {text && highlight(text + "\n")}
            </pre>
            <textarea
              aria-label="WATT source"
              spellCheck={false}
              autoCapitalize="off"
              autoCorrect="off"
              dir="ltr"
              ref={editor}
              value={text}
              readOnly={disabled}
              onChange={(e) => setText(e.target.value)}
              wrap="off"
              onScroll={(e) => {
                const el = e.currentTarget;
                if (code.current) {
                  code.current.scrollTop = el.scrollTop;
                  code.current.scrollLeft = el.scrollLeft;
                }
                if (nums.current) nums.current.scrollTop = el.scrollTop;
              }}
              onSelect={(e) => {
                const el = e.currentTarget;
                const before = el.value.slice(0, el.selectionStart);
                setPos([
                  before.split("\n").length,
                  before.length - before.lastIndexOf("\n"),
                ]);
              }}
              onKeyDown={(e) => {
                if (disabled) return;
                if (e.ctrlKey || e.metaKey) {
                  if (e.key === "s") {
                    e.preventDefault();
                    void task(async () => {
                      await save();
                    });
                  }
                  if (e.key === "Enter") {
                    e.preventDefault();
                    run();
                  }
                }
              }}
            />
            {!path && !busy && (
              <button className="empty" onClick={() => show("file")}>
                Create a file
              </button>
            )}
          </div>
        </div>
        <div className="terminal">
          <div className="bar">
            <Terminal />
            <b>Terminal</b>
            <span className="spacer" />
            <button
              className="quiet"
              disabled={busy}
              onClick={() => show("settings")}
            >
              MCP
            </button>
            <button className="quiet" onClick={() => setLines([])}>
              Clear
            </button>
          </div>
          <div ref={log} className="output" aria-live="polite">
            {!lines.length && (
              <div className="hint">
                Type <em>help</em> for commands or <em>library</em> to browse
                examples.{disk.model && " Try watt explain main.watt."}
              </div>
            )}
            {lines.map(({ label, text, bad }, i) => (
              <div key={i}>
                <em>$ {label}</em>
                <pre className={bad ? "bad" : ""}>{text}</pre>
              </div>
            ))}
          </div>
          <form
            className="prompt"
            onSubmit={(e) => {
              e.preventDefault();
              if (!busy) {
                action(cmd);
                setCmd("");
              }
            }}
          >
            <em title={absolute(cwd)}>{absolute(cwd)} $</em>
            <input
              aria-label="Terminal command"
              placeholder="run main.watt square 9"
              autoComplete="off"
              spellCheck={false}
              readOnly={busy}
              value={cmd}
              onChange={(e) => setCmd(e.target.value)}
            />
          </form>
        </div>
      </section>
      <footer>
        <span>
          <Check />
          {busy ? "Working…" : dirty ? "Unsaved changes" : "Ready"}
        </span>
        <span className="spacer" />
        <span>
          Ln {pos[0]}, Col {pos[1]}
        </span>
        <span>UTF-8</span>
        <span>{disk.toolset ? "Local tools" : "WATT"}</span>
      </footer>
      <dialog ref={modal} onCancel={close}>
        <div className="bar">
          <h2>
            {dialog === "directory"
              ? "New directory"
              : dialog === "file"
                ? "New file"
                : dialog === "library"
                  ? "Source library"
                  : dialog === "draft"
                    ? "Review draft"
                    : "Settings"}
          </h2>
          <span className="spacer" />
          <button
            className="icon"
            aria-label="Close"
            disabled={busy}
            onClick={close}
          >
            <X />
          </button>
        </div>
        {dialog === "settings" && (
          <>
            <p>
              Signed in as {name} ·{" "}
              <a href={signOut} target="_top">
                Sign out
              </a>
            </p>
            <Privacy />
            <h3>WATT toolset</h3>
            <p>
              {disk.toolset
                ? `Local · ${disk.toolset.folder} · built from revision ${disk.toolset.revision}`
                : "Bundled tools are active."}
            </p>
            {disk.toolset && (
              <button
                type="button"
                disabled={busy}
                onClick={() => switchTools(null)}
              >
                Restore bundled tools
              </button>
            )}
            <details>
              <summary>
                {disk.toolset ? "Rebuild local tools" : "Use a local toolset"}
              </summary>
              <p>
                In Library, choose Copy WATT toolchain. Review compiler.watt,
                shell.watt, source.watt and tools.watt before activating them.
                They can read this disk’s source files and change build and test
                results, including those returned to MCP clients. Later edits
                take effect only after you rebuild.
              </p>
              <form
                onSubmit={(event) => {
                  event.preventDefault();
                  const data = new FormData(event.currentTarget);
                  switchTools(String(data.get("folder")).trim());
                }}
              >
                <label>
                  Source folder under /home
                  <input
                    name="folder"
                    required
                    maxLength={110}
                    defaultValue={disk.toolset?.folder ?? "watt/bootstrap"}
                  />
                </label>
                {dirty && <p>Save your changes before building tools.</p>}
                <button disabled={busy || dirty} type="submit">
                  Build and activate
                </button>
              </form>
            </details>
            <h3>MCP connections</h3>
            <p>
              Connect an agent without an OpenAI key. Use this URL in a remote
              MCP client. For ChatGPT or Claude, choose OAuth with automatic
              registration where supported. For a bearer client, create a named
              token below.
            </p>
            <label>
              Server URL
              <input
                readOnly
                onFocus={(e) => e.target.select()}
                value={window.location.origin + "/api/mcp"}
              />
            </label>
            <p>
              Each connection can read all source files and run code and tests
              for 24 hours. Connect only trusted clients. Refresh the disk to
              see new connections.
            </p>
            {disk.connections.map((c) => (
              <div className="connection" key={c.id}>
                <div>
                  <strong>{c.label}</strong>
                  <small>
                    {c.writable ? "Read and write" : "Read only"} · Expires{" "}
                    {new Date(c.expires).toLocaleString()}
                  </small>
                </div>
                <button
                  disabled={busy}
                  onClick={() =>
                    void task(async () => {
                      await request("disconnect", { id: c.id });
                      setDisk({
                        ...disk,
                        connections: disk.connections.filter(
                          (item) => item.id !== c.id,
                        ),
                      });
                      setToken("");
                      print("MCP", c.label + " revoked.");
                    })
                  }
                >
                  Revoke
                </button>
              </div>
            ))}
            {token && (
              <label>
                New bearer token · Copy now. Keep it private.
                <input
                  type="password"
                  readOnly
                  value={token}
                  onFocus={(e) => e.target.select()}
                />
                <button
                  type="button"
                  onClick={() =>
                    void task(async () => {
                      await navigator.clipboard.writeText(token);
                      setToken("");
                      print("MCP", "Token copied.");
                    })
                  }
                >
                  Copy token
                </button>
              </label>
            )}
            <form
              onSubmit={(e) => {
                e.preventDefault();
                const form = e.currentTarget;
                const data = new FormData(form);
                const writable = data.has("write");
                if (
                  writable &&
                  !confirm("Allow this client to replace files on your disk?")
                )
                  return;
                void task(async () => {
                  const { token, ...connection } = await request<
                    Connection & { token: string }
                  >("connect", { label: data.get("label"), writable });
                  setToken(token);
                  form.reset();
                  setDisk({
                    ...disk,
                    connections: [...disk.connections, connection],
                  });
                });
              }}
            >
              <label>
                Connection name
                <input
                  name="label"
                  placeholder="My coding agent"
                  maxLength={50}
                  required
                />
              </label>
              <label className="choice">
                <input name="write" type="checkbox" /> Allow this client to
                create and replace source files, create directories and remove
                empty directories
              </label>
              <button
                type="submit"
                disabled={busy || disk.connections.length >= 12}
              >
                Create token
              </button>
            </form>
            <ModelSettings
              saved={disk.model}
              ready={disk.ready}
              busy={busy}
              task={task}
              load={async (key) =>
                (await request<{ models: string[] }>("models", { key })).models
              }
              save={async (model, key, accepted) => {
                if (key) await request("configure", { key, model, accepted });
                else await request("select_model", { model });
                setDisk({ ...disk, model });
                close();
                print("Settings", "Agent model saved · " + model);
              }}
              remove={async () => {
                await request("forget");
                setDisk({ ...disk, model: null });
                close();
                print("Settings", "Key removed.");
              }}
            />
            <h3>Workspace data</h3>
            <button
              type="button"
              disabled={busy}
              onClick={() => {
                if (
                  prompt(
                    "Delete all files, the API key and MCP connections for this account? Type ERASE to confirm.",
                  ) === "ERASE"
                )
                  void task(async () => {
                    await request("erase", { confirm: "ERASE" });
                    window.location.reload();
                  });
              }}
            >
              Erase my workspace
            </button>
          </>
        )}
        {(dialog === "file" || dialog === "directory") && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              const file = new FormData(e.currentTarget).get("path");
              void task(async () => {
                await execute((dialog === "file" ? "new " : "mkdir ") + file);
                close();
              });
            }}
          >
            <label>
              {dialog === "file" ? "File name" : "Directory name"} in{" "}
              {absolute(cwd)}
              <input
                name="path"
                autoFocus
                required
                pattern={
                  dialog === "file"
                    ? String.raw`[a-zA-Z0-9_][a-zA-Z0-9_.\-]*\.watt?`
                    : String.raw`[a-zA-Z0-9_][a-zA-Z0-9_.\-]*`
                }
                placeholder={dialog === "file" ? "example.watt" : "src"}
              />
            </label>
            <button className="primary" disabled={busy}>
              {dialog === "file" ? "Create file" : "Create directory"}
            </button>
          </form>
        )}
        {dialog === "library" && (
          <Library
            busy={busy}
            organizations={library}
            install={(files) => void task(() => install(files))}
          />
        )}
        {dialog === "draft" && draft && (
          <>
            <p>
              {draft.path} · {draft.output}
            </p>
            <pre className="preview">{draft.source}</pre>
            <p>
              Model output can be incorrect. Review all changes. Saving replaces
              any existing content at this path.
            </p>
            <div className="copy-buttons">
              <button disabled={busy} onClick={close}>
                Discard
              </button>
              <button
                className="primary"
                disabled={busy}
                onClick={() =>
                  void task(async () => {
                    await request("write_source", {
                      path: draft.path,
                      source: draft.source,
                      revision: draft.revision,
                    });
                    await reload(draft.path);
                    setCwd(parent(draft.path));
                    close();
                  })
                }
              >
                Save draft
              </button>
            </div>
          </>
        )}
        {error && (
          <p role="alert" className="bad">
            {error}
          </p>
        )}
      </dialog>
    </main>
  );
}

function ModelSettings({
  saved,
  ready,
  busy,
  task,
  load,
  save,
  remove,
}: {
  saved: string | null;
  ready: boolean;
  busy: boolean;
  task: (fn: () => Promise<void>) => Promise<void>;
  load: (key?: string) => Promise<string[]>;
  save: (model: string, key: string, accepted: boolean) => Promise<void>;
  remove: () => Promise<void>;
}) {
  const apiKey = useRef<HTMLInputElement>(null);
  const [entered, setEntered] = useState(false);
  const [model, setModel] = useState(saved ?? "gpt-6.2-sol");
  const [models, setModels] = useState<string[] | null>(null);
  const replace = !saved || entered;
  return (
    <>
      <h3>OpenAI · Optional</h3>
      <p>
        {!ready
          ? "Server encryption is unavailable."
          : saved
            ? "Key saved. Leave the key blank to change only the model."
            : "AI commands stay off without a saved key."}{" "}
        MCP tools cannot access your key. Use a dedicated, restricted project
        key and monitor spending.
      </p>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          const data = new FormData(e.currentTarget);
          void task(() =>
            save(
              model.trim(),
              String(data.get("key") ?? "").trim(),
              data.has("accepted"),
            ),
          );
        }}
      >
        <label>
          {saved ? "Replace API key (optional)" : "API key"}
          <input
            ref={apiKey}
            type="password"
            autoComplete="new-password"
            name="key"
            required={!saved}
            disabled={busy}
            maxLength={515}
            placeholder="sk-…"
            onChange={(e) => {
              setEntered(Boolean(e.currentTarget.value.trim()));
              setModels(null);
            }}
          />
        </label>
        <button
          type="button"
          disabled={busy || (!entered && !saved)}
          onClick={() => {
            const key = apiKey.current?.value.trim() || undefined;
            void task(async () => setModels(await load(key)));
          }}
        >
          {models ? "Refresh models" : "Load models"}
        </button>
        <p>
          Request model IDs from OpenAI using{" "}
          {entered
            ? "the entered key"
            : saved
              ? "your saved key"
              : "the key above"}
          . This does not save a new key. Choose a text model that supports the
          Responses API.
        </p>
        {models &&
          (models.length ? (
            <label>
              Available models ({models.length})
              <select
                disabled={busy}
                value={models.includes(model) ? model : ""}
                onChange={(e) => setModel(e.target.value)}
              >
                <option value="" disabled>
                  Choose a model
                </option>
                {models.map((id) => (
                  <option key={id} value={id}>
                    {id}
                  </option>
                ))}
              </select>
            </label>
          ) : (
            <p>No models returned. Check your key permissions.</p>
          ))}
        <label>
          Model ID
          <input
            name="model"
            disabled={busy}
            value={model}
            onChange={(e) => setModel(e.target.value)}
            required
            maxLength={128}
            placeholder="gpt-6.2-sol"
          />
        </label>
        {models && !models.includes(model) && (
          <p role="status">
            This ID is missing from the list. Check model access before using AI
            commands.
          </p>
        )}
        {replace && (
          <label className="choice">
            <input name="accepted" type="checkbox" required />I choose to store
            my own encrypted key in this profile. I authorize this server to
            decrypt it for model listing and AI commands and accept
            responsibility for API charges. I can remove it at any time.
          </label>
        )}
        <button
          className="primary"
          disabled={!ready || busy || (!replace && model === saved)}
        >
          {replace ? "Save encrypted key" : "Save model"}
        </button>
        {saved && (
          <button
            type="button"
            disabled={busy}
            onClick={() => {
              if (confirm("Delete your saved API key?")) void task(remove);
            }}
          >
            Remove key
          </button>
        )}
      </form>
    </>
  );
}
