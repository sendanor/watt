export default function Privacy({ local = false }: { local?: boolean }) {
  return (
    <details>
      <summary>Privacy and data controls</summary>
      <p>
        {local ? "This local WATT Studio is operated by your computer's administrator. Your private workspace and local sign-in session are stored on this computer; Cloudflare and Sites are not required." :
          "Sendanor operates WATT Studio. Sites supplies your site-specific ID, email and display name. We show your name or email and use the ID to isolate your workspace. We store files and preferences in the hosted database to deliver the service you request."}
        {" "}Usage counters enforce abuse limits. Do not enter sensitive personal
        data or secrets in source files.
      </p>
      <p>
        Connected MCP clients can read your files and run code. Clients with
        write access can also replace files, create directories and remove empty
        directories. Only connect clients you trust. Client providers handle
        data under their own policies. External connections expire after 24
        hours.
      </p>
      <p>
        With your consent, the server stores an encrypted OpenAI key for AI
        commands. When you load models, the server uses your entered or saved
        key to request model IDs from OpenAI. Loading the list does not save a
        new key. For AI commands, the server decrypts your saved key to send
        your question, selected code or excerpt, explicit library and test
        inputs and selected model to OpenAI after confirmation. Requests can
        incur API charges. The Assistant sends your conversation and any saved
        files it reads from your selection for that message. Studio saves your
        messages and the assistant’s visible replies in your profile. You can
        delete conversations in the Assistant. Hosting and API providers may
        retain logs under their own policies.
      </p>
      <p>
        Files, conversations and settings remain until you remove them. Use Settings to
        withdraw consent by removing your key or to erase your workspace.
        Deleting a key here does not revoke it at OpenAI. Provider backups may
        outlive deletion. For access, correction, export, erasure or objections,
        {local ? "contact the administrator of this local installation." :
          <>contact <a href="mailto:info@sendanor.fi">info@sendanor.fi</a>. You may also contact your data protection authority.</>}
      </p>
    </details>
  );
}
