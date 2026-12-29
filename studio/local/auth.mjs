// A single local owner, independent of Sites identity. Credentials are random
// 256-bit secrets; only their SHA-256 digests are stored for authentication.
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
const tokenPattern = /^watt_local_[0-9a-f]{64}$/;
const sessionPattern = /^watt_session_[0-9a-f]{64}$/;
const digest = value => createHash("sha256").update(value).digest("hex");
const random = () => randomBytes(32).toString("hex");
const day = 86_400_000;
function cookieName(origin) {
  const prefix = "http://127.0.0.1:";
  if (typeof origin !== "string" || !origin.startsWith(prefix)) throw Error("Invalid local session origin");
  const port = origin.slice(prefix.length);
  if (!/^[1-9][0-9]{0,4}$/.test(port) || Number(port) > 65535) throw Error("Invalid local session origin");
  return "watt_local_session_" + port;
}

export function initOwner(database) {
  database.exec(`
    CREATE TABLE watt_local_owner (id text PRIMARY KEY, digest text NOT NULL);
    CREATE TABLE watt_local_sessions (digest text PRIMARY KEY, expires integer NOT NULL, audience text NOT NULL);
  `);
  const owner = "local:" + random();
  const token = "watt_local_" + random();
  database.prepare("INSERT INTO watt_local_owner VALUES (?,?)").run(owner, digest(token));
  return token;
}

export function localAuth(database, now = Date.now) {
  const rows = database.prepare("SELECT id,digest FROM watt_local_owner").all();
  if (rows.length !== 1 || !/^local:[0-9a-f]{64}$/.test(rows[0].id) ||
      !/^[0-9a-f]{64}$/.test(rows[0].digest)) throw Error("Invalid local owner; initialize a new state directory");
  // An early local draft had host-wide sessions. Upgrade its local-only
  // table by revoking those unbound sessions, retaining owner and disk.
  const columns = database.prepare("PRAGMA table_info(watt_local_sessions)").all().map(row => row.name);
  if (columns.join(",") === "digest,expires") {
    database.exec("BEGIN IMMEDIATE");
    try {
      database.exec("ALTER TABLE watt_local_sessions ADD COLUMN audience text NOT NULL DEFAULT ''; DELETE FROM watt_local_sessions; COMMIT");
    } catch (error) {
      database.exec("ROLLBACK");
      throw error;
    }
  } else if (columns.join(",") !== "digest,expires,audience") {
    throw Error("Invalid local session schema");
  }
  const owner = rows[0].id;
  const expected = Buffer.from(rows[0].digest, "hex");
  let window = 0, attempts = 0;
  function session(headers, origin) {
    const name = cookieName(origin);
    // Reject ambiguous duplicate cookies instead of choosing one.
    const values = (headers.get("cookie") ?? "").split(";")
      .map(value => value.trim()).filter(value => value.startsWith(name + "="));
    if (values.length !== 1) return null;
    const token = values[0].slice(name.length + 1);
    if (!sessionPattern.test(token)) return null;
    const hash = digest(token);
    const row = database.prepare("SELECT expires FROM watt_local_sessions WHERE digest=? AND audience=?").get(hash, origin);
    return row && row.expires > now() ? { owner, hash } : null;
  }
  return {
    session,
    login(token, origin) {
      const name = cookieName(origin);
      const current = now();
      const elapsed = Math.floor(current / 60_000);
      if (elapsed !== window) { window = elapsed; attempts = 0; }
      if (++attempts > 10) return { limited: true };
      if (typeof token !== "string" || !tokenPattern.test(token) ||
          !timingSafeEqual(expected, Buffer.from(digest(token), "hex"))) return {};
      database.prepare("DELETE FROM watt_local_sessions WHERE expires<=?").run(current);
      // Bound the number of unexpired sessions, retaining persistent sessions
      // across normal restarts but not accumulating an unbounded table.
      database.prepare("DELETE FROM watt_local_sessions WHERE digest NOT IN (SELECT digest FROM watt_local_sessions ORDER BY expires DESC LIMIT 15)").run();
      const key = "watt_session_" + random();
      database.prepare("INSERT INTO watt_local_sessions VALUES (?,?,?)").run(digest(key), current + day, origin);
      return { cookie: name + "=" + key + "; Path=/; HttpOnly; SameSite=Strict; Max-Age=86400" };
    },
    logout(headers, origin) {
      const current = session(headers, origin);
      if (current) database.prepare("DELETE FROM watt_local_sessions WHERE digest=?").run(current.hash);
      return cookieName(origin) + "=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0";
    },
  };
}
