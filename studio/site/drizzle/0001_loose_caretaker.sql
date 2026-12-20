CREATE TABLE `connections` (
	`owner` text PRIMARY KEY NOT NULL,
	`digest` text NOT NULL,
	`expires` integer NOT NULL,
	`writable` integer NOT NULL
);
--> statement-breakpoint
CREATE UNIQUE INDEX `connections_digest_unique` ON `connections` (`digest`);--> statement-breakpoint
CREATE TABLE `limits` (
	`bucket` text PRIMARY KEY NOT NULL,
	`until` integer NOT NULL,
	`used` integer NOT NULL
);
