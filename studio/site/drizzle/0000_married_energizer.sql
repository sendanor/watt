CREATE TABLE `credentials` (
	`owner` text PRIMARY KEY NOT NULL,
	`envelope` text NOT NULL,
	`model` text NOT NULL
);
--> statement-breakpoint
CREATE TABLE `disks` (
	`owner` text PRIMARY KEY NOT NULL,
	`revision` integer NOT NULL,
	`files` text NOT NULL
);
