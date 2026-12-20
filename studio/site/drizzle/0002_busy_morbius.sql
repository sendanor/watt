CREATE TABLE `clients` (
	`id` text PRIMARY KEY NOT NULL,
	`redirect` text NOT NULL
);
--> statement-breakpoint
CREATE TABLE `grants` (
	`id` text PRIMARY KEY NOT NULL,
	`owner` text NOT NULL,
	`label` text NOT NULL,
	`digest` text NOT NULL,
	`expires` integer NOT NULL,
	`writable` integer NOT NULL,
	`client` text,
	`challenge` text,
	`audience` text NOT NULL
);
--> statement-breakpoint
CREATE UNIQUE INDEX `grants_digest_unique` ON `grants` (`digest`);--> statement-breakpoint
CREATE INDEX `grants_owner` ON `grants` (`owner`);