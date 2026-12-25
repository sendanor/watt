import { index, primaryKey, integer, sqliteTable, text } from "drizzle-orm/sqlite-core";

export const disks = sqliteTable("disks", {
  owner: text("owner").primaryKey(),
  revision: integer("revision").notNull(),
  files: text("files").notNull(),
});
export const credentials = sqliteTable("credentials", {
  owner: text("owner").primaryKey(),
  envelope: text("envelope").notNull(),
  model: text("model").notNull(),
});
export const connections = sqliteTable("connections", {
  owner: text("owner").primaryKey(),
  digest: text("digest").notNull().unique(),
  expires: integer("expires").notNull(),
  writable: integer("writable").notNull(),
});
export const limits = sqliteTable("limits", {
  bucket: text("bucket").primaryKey(),
  until: integer("until").notNull(),
  used: integer("used").notNull(),
});
export const grants = sqliteTable(
  "grants",
  {
    id: text("id").primaryKey(),
    owner: text("owner").notNull(),
    label: text("label").notNull(),
    digest: text("digest").notNull().unique(),
    expires: integer("expires").notNull(),
    writable: integer("writable").notNull(),
    client: text("client"),
    challenge: text("challenge"),
    audience: text("audience").notNull(),
  },
  (table) => [index("grants_owner").on(table.owner)],
);
export const clients = sqliteTable("clients", {
  id: text("id").primaryKey(),
  redirect: text("redirect").notNull(),
});

// A manifest in disks selects the committed revision for this owner.
export const diskParts = sqliteTable("disk_parts", {
  owner: text("owner").notNull(),
  path: text("path").notNull(),
  body: text("body").notNull(),
}, (table) => [primaryKey({ columns: [table.owner, table.path] })]);

export const assistantThreads = sqliteTable("assistant_threads", {
  owner: text("owner").notNull(),
  id: text("id").notNull(),
  title: text("title").notNull(),
  revision: integer("revision").notNull(),
  messages: text("messages").notNull(),
  updated: integer("updated").notNull(),
  attempt: text("attempt"),
  expires: integer("expires"),
}, (table) => [primaryKey({ columns: [table.owner, table.id] })]);
