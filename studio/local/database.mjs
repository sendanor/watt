// SQLite adapter for the D1-shaped interface consumed by the shared Studio
// service. Only the local host owns the database connection.
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";

function transaction(database, action) {
  database.exec("BEGIN IMMEDIATE");
  try {
    const result = action();
    database.exec("COMMIT");
    return result;
  } catch (error) {
    database.exec("ROLLBACK");
    throw error;
  }
}

export function d1(database) {
  const bindings = new WeakMap();
  function prepare(sql) {
    const statement = database.prepare(sql);
    return {
      bind(...args) {
        const bound = {
          first: async () => statement.get(...args) ?? null,
          all: async () => ({ results: statement.all(...args) }),
          run: async () => ({ meta: statement.run(...args) }),
        };
        bindings.set(bound, () => ({ meta: statement.run(...args) }));
        return bound;
      },
    };
  }
  return {
    prepare,
    async batch(statements, signal, publish) {
      // As in D1, either every statement commits or none does. Reject
      // statements from another connection before starting a transaction.
      const actions = statements.map(statement => {
        const action = bindings.get(statement);
        if (!action) throw Error("Invalid database batch statement");
        return action;
      });
      // Once begun, the synchronous transaction owns commit or rollback.
      signal?.throwIfAborted();
      const write = () => transaction(database, () => actions.map(action => action()));
      // Publication bookkeeping and SQLite COMMIT share a synchronous turn.
      return publish ? publish(write) : write();
    },
  };
}

export function migrate(database, directory) {
  const journal = JSON.parse(readFileSync(join(directory, "meta/_journal.json"), "utf8"));
  if (journal.dialect !== "sqlite" || !Array.isArray(journal.entries)) throw Error("Invalid migration journal");
  transaction(database, () => {
    database.exec("CREATE TABLE IF NOT EXISTS watt_local_migrations (idx integer PRIMARY KEY, tag text NOT NULL, sha256 text NOT NULL)");
    const applied = database.prepare("SELECT idx, tag, sha256 FROM watt_local_migrations ORDER BY idx").all();
    if (applied.length > journal.entries.length) throw Error("Database is newer than these migrations");
    for (const [index, entry] of journal.entries.entries()) {
      if (entry.idx !== index || !/^[0-9]{4}_[a-z][a-z0-9_]*$/.test(entry.tag)) throw Error("Invalid migration order");
      const source = readFileSync(join(directory, entry.tag + ".sql"), "utf8");
      const sha256 = createHash("sha256").update(source).digest("hex");
      if (index < applied.length) {
        const row = applied[index];
        if (row.idx !== index || row.tag !== entry.tag || row.sha256 !== sha256) throw Error("Applied migration changed");
      } else {
        database.exec(source);
        database.prepare("INSERT INTO watt_local_migrations VALUES(?,?,?)").run(index, entry.tag, sha256);
      }
    }
  });
}

export function openDatabase(path, migrations) {
  const database = new DatabaseSync(path);
  try {
    database.exec("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON");
    migrate(database, migrations);
    return database;
  } catch (error) {
    database.close();
    throw error;
  }
}
