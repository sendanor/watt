"use client";

import { MessageSquare } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";

type Summary = { id: string; title: string; revision: number };
type Thread = Summary & { messages: { role: "user" | "assistant"; content: string }[] };
type Draft = { text: string; files: string[]; diskRevision?: number };
type Request = <T>(action: string, params?: Record<string, unknown>) => Promise<T>;

const empty: Draft = { text: "", files: [] };
const fresh = (id: string): Thread => ({ id, title: "", revision: 0, messages: [] });

export default function Assistant({
  request, model, path, dirty, diskRevision, settings,
}: {
  request: Request;
  model: string | null;
  path: string;
  dirty: boolean;
  diskRevision: number;
  settings: () => void;
}) {
  const panel = useRef<HTMLDialogElement>(null);
  const [id, setId] = useState("");
  const [threads, setThreads] = useState<Record<string, Thread>>({});
  const [readLimit, setReadLimit] = useState(2);
  const [summaries, setSummaries] = useState<Summary[]>([]);
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [pending, setPending] = useState<Record<string, string>>({});
  const history = useRef<HTMLDivElement>(null);
  const scroll = useRef(new Map<string, number>());
  const deleted = useRef(new Set<string>());
  const activeSend = useRef(new Set<string>());
  const listing = useRef(0);
  const thread = threads[id];
  const draft = drafts[id] ?? empty;
  const staleFiles = draft.files.length > 0 && draft.diskRevision !== diskRevision;
  const unsaved = Object.values(threads).filter(item => item.revision === 0 &&
    (item.id === id || drafts[item.id]?.text || drafts[item.id]?.files.length || pending[item.id]));

  useLayoutEffect(() => {
    if (history.current) history.current.scrollTop = scroll.current.get(id) ?? history.current.scrollHeight;
  }, [id, thread?.revision]);

  function error(forId: string, cause: unknown) {
    setErrors(old => ({ ...old, [forId]: cause instanceof Error ? cause.message : "The request failed." }));
  }
  function updateDraft(next: Draft) {
    setDrafts(old => ({ ...old, [id]: next }));
  }
  function start() {
    const next = crypto.randomUUID();
    setThreads(old => ({ ...old, [next]: fresh(next) }));
    setId(next);
  }
  async function openPanel() {
    panel.current?.showModal();
    setErrors(old => ({ ...old, "": "" }));
    if (!id) start();
    const version = ++listing.current;
    try {
      const result = await request<{ threads: Summary[]; readLimit: number }>("assistant_list");
      if (listing.current === version) {
        setSummaries(result.threads);
        setReadLimit(result.readLimit);
      }
    } catch (cause) {
      error("", cause);
    }
  }
  async function select(next: string) {
    setId(next);
    if (threads[next]?.revision === 0 || activeSend.current.has(next)) return;
    try {
      const loaded = await request<Thread>("assistant_open", { id: next });
      if (deleted.current.has(next)) return;
      setThreads(old => old[next] && old[next].revision > loaded.revision ? old : { ...old, [next]: loaded });
    } catch (cause) {
      error(next, cause);
    }
  }
  async function send() {
    const sentTo = id;
    const outgoing = draft;
    if (!model || !thread || !outgoing.text.trim() || staleFiles || activeSend.current.has(sentTo)) return;
    activeSend.current.add(sentTo);
    ++listing.current;
    setPending(old => ({ ...old, [sentTo]: outgoing.text.trim() }));
    setErrors(old => ({ ...old, [sentTo]: "" }));
    try {
      const saved = await request<Thread>("assistant_send", {
        id: sentTo, revision: thread.revision, message: outgoing.text, files: outgoing.files, diskRevision: outgoing.diskRevision,
      });
      scroll.current.delete(sentTo);
      setThreads(old => ({ ...old, [sentTo]: saved }));
      setSummaries(old => [saved, ...old.filter(item => item.id !== sentTo)]);
      setDrafts(old => old[sentTo] === outgoing ? { ...old, [sentTo]: empty } : old);
    } catch (cause) {
      error(sentTo, cause);
    } finally {
      activeSend.current.delete(sentTo);
      setPending(old => ({ ...old, [sentTo]: "" }));
    }
  }
  async function remove() {
    const removed = id;
    if (!thread?.revision || activeSend.current.has(removed) || !confirm("Delete this conversation?")) return;
    try {
      await request("assistant_delete", { id: removed });
      ++listing.current;
      deleted.current.add(removed);
      setSummaries(old => old.filter(item => item.id !== removed));
      setThreads(old => {
        const next = { ...old };
        delete next[removed];
        return next;
      });
      // Keep another conversation selected if the user moved while deleting.
      setId(current => current === removed ? "" : current);
    } catch (cause) {
      error(removed, cause);
    }
  }

  return <>
    <button className="quiet" type="button" onClick={() => void openPanel()} title="Open assistant" aria-label="Assistant">
      <MessageSquare aria-hidden="true" />
      <span>Assistant</span>
    </button>
    <dialog ref={panel} className="assistant-dialog" aria-labelledby="assistant-title">
      <div className="bar">
        <b id="assistant-title">Assistant</b>
        <span className="spacer" />
        <button type="button" onClick={() => panel.current?.close()}>Close</button>
      </div>
      <div className="assistant-nav">
        <label>
          Conversation
          <select value={id} onChange={(event) => void select(event.target.value)}>
            <option value="" disabled>Choose a conversation</option>
            {unsaved.map(item => <option value={item.id} key={item.id}>
              {drafts[item.id]?.text.trim().slice(0, 60) || "New conversation"}
            </option>)}
            {summaries.map(item => <option value={item.id} key={item.id}>{item.title}</option>)}
          </select>
        </label>
        <button type="button" onClick={start}>New conversation</button>
        {Boolean(thread?.revision) && <button type="button" disabled={Boolean(pending[id])} onClick={() => void remove()}>Delete</button>}
      </div>
      {!model ? <p>
        Save an OpenAI API key and choose a model in{" "}
        <button type="button" onClick={() => { panel.current?.close(); settings(); }}>Settings</button>.
      </p> : <p className="assistant-model">OpenAI · {model}</p>}
      <div ref={history} className="assistant-history" role="log" aria-label="Conversation messages" key={id}
        onScroll={event => scroll.current.set(id, event.currentTarget.scrollTop)}>
        {!thread?.messages.length && <p>Ask a WATT question or attach saved files for the assistant to read.</p>}
        {thread?.messages.map((item, index) => <article key={index}>
          <b>{item.role === "user" ? "You" : "Assistant"}</b>
          <p>{item.content}</p>
        </article>)}
        {pending[id] && <article><b>You</b><p>{pending[id]}</p></article>}
      </div>
      {pending[id] && <p role="status">Waiting for OpenAI…</p>}
      {(errors[id] || errors[""]) && <p role="alert" className="bad">{errors[id] || errors[""]}</p>}
      <form className="assistant-compose" onSubmit={(event) => { event.preventDefault(); void send(); }}>
        <label>
          Message
          <textarea rows={3} value={draft.text} disabled={!thread}
            onChange={(event) => updateDraft({ ...draft, text: event.target.value })}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                void send();
              }
            }} />
        </label>
        <div className="assistant-files">
          <button type="button" disabled={!thread || !path || dirty || staleFiles || !/\.watt?$/.test(path) || draft.files.includes(path) || draft.files.length >= readLimit}
            onClick={() => updateDraft({ ...draft, files: [...draft.files, path], diskRevision })}>
            Attach current saved file
          </button>
          <span>{draft.files.length} / {readLimit} attached</span>
          {draft.files.map(file => <button key={file} type="button" onClick={() => updateDraft({ ...draft, files: draft.files.filter(item => item !== file) })}>
            Remove {file}
          </button>)}
        </div>
        {staleFiles && <p role="status">The disk changed. Remove and reattach files before sending.</p>}
        <p>Enter sends. Shift+Enter adds a line.</p>
        <p>OpenAI receives this conversation and can read the files attached to this message. Review suggested edits in the editor.</p>
        <button className="primary" type="submit" disabled={!model || !thread || !draft.text.trim() || staleFiles || Boolean(pending[id])}>Send</button>
      </form>
    </dialog>
  </>;
}
