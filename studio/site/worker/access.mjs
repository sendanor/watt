const minute = 60000,
  day = 1440 * minute;
export const hex = (bytes) => Array.from(bytes, (v) => v.toString(16).padStart(2, "0")).join("");
export async function digest(text) {
  return hex(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text))));
}

// D1 serializes each conditional UPSERT. A rejected or cancelled operation
// never refunds its reservation. An expired window is replaced in place.
async function reserve(db, bucket, period, limit, now) {
  const until = (Math.floor(now / period) + 1) * period;
  const result = await db
    .prepare(
      `INSERT INTO limits(bucket,until,used) VALUES(?,?,1)
        ON CONFLICT(bucket) DO UPDATE SET until=excluded.until,
        used=CASE WHEN limits.until < excluded.until THEN 1 ELSE limits.used+1 END
        WHERE limits.until < excluded.until OR (limits.until=excluded.until AND limits.used < ?)`,
    )
    .bind(bucket, until, limit)
    .run();
  return result.meta.changes === 1;
}
export function integerSetting(env, name, fallback, minimum = 0) {
  const value = env[name] ?? String(fallback);
  const number = Number(value);
  if (!/^[0-9]+$/.test(value) || !Number.isSafeInteger(number) || number < minimum)
    throw Error(name + " must be an integer of at least " + minimum + ".");
  return number;
}

export function aiPolicy(env) {
  return [
    integerSetting(env, "WATT_STUDIO_AI_USER_PER_MINUTE", 3, 1),
    integerSetting(env, "WATT_STUDIO_AI_SITE_PER_MINUTE", 30, 1),
    integerSetting(env, "WATT_STUDIO_AI_USER_PER_DAY", 25, 1),
    integerSetting(env, "WATT_STUDIO_AI_SITE_PER_DAY", 300, 1),
  ];
}

export async function allowed(db, owner, kind, now = Date.now(), env = {}) {
  const identity = await digest("limits:" + owner);
  const policy =
    kind === "ai"
      ? aiPolicy(env)
      : kind === "catalog"
        ? [6, 60, 60, 600]
        : kind === "compute"
          ? [20, 180, 500, 5000]
          : [90, 900, 3000, 30000];
  for (const [suffix, period, offset] of [
    ["minute", minute, 0],
    ["day", day, 2],
  ]) {
    const scope = kind + ":" + suffix + ":";
    if (
      !(await reserve(db, scope + "user:" + identity, period, policy[offset], now)) ||
      !(await reserve(db, scope + "site", period, policy[offset + 1], now))
    )
      return false;
  }
  return true;
}

export const random = () => hex(crypto.getRandomValues(new Uint8Array(32)));
export async function grants(db, owner) {
  const { results } = await db
    .prepare(
      "SELECT id,label,expires,writable FROM grants WHERE owner=? AND expires>? AND challenge IS NULL ORDER BY expires",
    )
    .bind(owner, Date.now())
    .all();
  return results;
}

// Authorization codes and bearer credentials have disjoint prefixes. Only a
// successful, one-use code exchange turns a pending grant into an active one.
export async function issue(db, owner, audience, label, writable, client = null, challenge = null) {
  if (typeof label !== "string" || !label.trim() || label.length > 50 || /[\x00-\x1f]/.test(label))
    throw Error("Invalid label");
  const id = crypto.randomUUID();
  const token = (challenge ? "code_" : "watt_") + random();
  const now = Date.now(),
    expires = now + (challenge ? 120000 : day);
  await db.prepare("DELETE FROM grants WHERE owner=? AND expires<=?").bind(owner, now).run();
  const result = await db
    .prepare(
      `INSERT INTO grants(id,owner,label,digest,expires,writable,client,challenge,audience)
        SELECT ?,?,?,?,?,?,?,?,? WHERE (SELECT COUNT(*) FROM grants WHERE owner=?)<12`,
    )
    .bind(
      id,
      owner,
      label,
      await digest(token),
      expires,
      writable ? 1 : 0,
      client,
      challenge,
      audience,
      owner,
    )
    .run();
  if (result.meta.changes !== 1) throw Error("Too many grants");
  return { token, id, label, expires, writable };
}
export async function authenticate(db, header, audience) {
  if (!/^Bearer watt_[0-9a-f]{64}$/.test(header)) return null;
  return db
    .prepare(
      "SELECT owner,writable FROM grants WHERE digest=? AND expires>? AND challenge IS NULL AND audience=?",
    )
    .bind(await digest(header.slice(7)), Date.now(), audience)
    .first();
}
